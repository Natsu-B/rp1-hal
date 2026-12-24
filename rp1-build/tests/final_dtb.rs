//! `cargo rp1 check --dtb` must reject ownership conflicts in the final DTB.
use rp1_build::{
    generate,
    metadata::{Declaration, I2cPins, Instance, SpiPins},
    overlay,
};
use std::{fs, path::Path, process::Command};

/// Synthetic CM5 board DTB; `@EXTRA_RESERVED@` / `@EXTRA_RP1@` are substitution points.
const BASE: &str = include_str!("fixtures/board.dts");

fn declaration() -> Declaration {
    toml::from_str(
        r#"
board="rpi-cm5"
log={sink="uart0",baudrate=115200}
[proc0]
gpio=[22]
[proc1]
gpio=[27]
"#,
    )
    .unwrap()
}

fn dtc(dir: &Path, name: &str, source: &str) -> std::path::PathBuf {
    let dts = dir.join(format!("{name}.dts"));
    let out = dir.join(format!("{name}.dtb"));
    fs::write(&dts, source).unwrap();
    let o = Command::new("dtc")
        .args(["-@", "-q", "-I", "dts", "-O", "dtb", "-o"])
        .arg(&out)
        .arg(&dts)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    out
}

fn apply_declaration(d: &Declaration, source: &str) -> (rp1_build::fdt::Fdt, Vec<u8>) {
    let tmp = tempfile::tempdir().unwrap();
    let base = dtc(
        tmp.path(),
        "base",
        &source
            .replace("@EXTRA_RESERVED@", "")
            .replace("@EXTRA_RP1@", ""),
    );
    let a = generate("test", "0.1.0", d, [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    let merged = tmp.path().join("merged.dtb");
    overlay::apply(&base, &app, &merged).unwrap();
    (
        rp1_build::fdt::Fdt::parse(&fs::read(merged).unwrap()).unwrap(),
        a.note,
    )
}

/// `host_irq = true` adds a UIO child of rp1 on MSI-X vector 29, TIMER alarm 3 (edge), not hwirq 58, whose
/// `reg` decodes with rp1's two-cell bus and whose interrupt parent is rp1 itself.
#[test]
fn host_irq_adds_an_rp1_child_uio_on_the_timer_alarm3_vector() {
    let d: Declaration = toml::from_str(
        r#"
log = { sink = "uart0", baudrate = 115200 }
startup_doorbell = 26
[proc0]
wait_timer = "ALARM1"
[proc1]
gpio = [27]
host_irq = true
"#,
    )
    .unwrap();
    let (fdt, note) = apply_declaration(&d, BASE);
    assert!(rp1_dt_check(&fdt, &note).is_empty());
    let rp1 = fdt.label("rp1").unwrap();
    let irq = fdt.child(rp1, "rp1-irq@c040108000").unwrap();
    assert_eq!(fdt.reg(irq).unwrap(), [(0xc0_4010_8000, 0x4000)]);
    assert_eq!(fdt.cells(irq, "interrupts").unwrap(), [29, 1]);
    assert_eq!(rp1_proto::irq::VECTOR, 29);
    // of_irq_find_parent: no interrupt-parent of its own, so the DT parent, which is the
    // interrupt controller with two cells.
    assert!(fdt.prop(irq, "interrupt-parent").is_none());
    assert!(fdt.prop(rp1, "interrupt-controller").is_some());
    assert_eq!(fdt.cells(rp1, "#interrupt-cells").unwrap(), [2]);
    assert_eq!(fdt.strings(irq, "linux,uio-name"), ["rp1:irq"]);
    assert!(fdt.enabled(irq));
}

/// `host_irq` owns TIMER alarm 3, whose interrupt is the host vector; other alarms stay free.
#[test]
fn host_irq_owns_timer_alarm3() {
    for (owner, alarm, ok) in [
        ("proc1", "ALARM3", false),
        ("proc0", "ALARM3", false),
        ("proc1", "ALARM2", true),
    ] {
        // host_irq belongs to a link, which needs the startup doorbell and proc0's wait timer.
        let timer = format!("timer = [\"{alarm}\"]\n");
        let (proc0, proc1) = if owner == "proc1" {
            (String::new(), timer)
        } else {
            (timer, String::new())
        };
        let text = format!(
            "startup_doorbell = 26\n[proc0]\nwait_timer = \"ALARM1\"\n{proc0}\
             [proc1]\nhost_irq = true\n{proc1}"
        );
        let d: Declaration =
            toml::from_str(&text).unwrap_or_else(|e| panic!("{owner} {alarm}: {e}"));
        let r = generate("test", "0.1.0", &d, [0; 32], [0; 20]);
        match (r, ok) {
            (Ok(_), true) => {}
            (Err(e), false) => assert!(e.to_string().contains("TIMER.ALARM3"), "{e}"),
            (r, _) => panic!("{owner} {alarm}: {:?}", r.err()),
        }
    }
}

#[test]
fn host_irq_has_one_owner() {
    let d: Declaration = toml::from_str(
        r#"
[proc0]
host_irq = true
[proc1]
host_irq = true
"#,
    )
    .unwrap();
    let Err(e) = generate("test", "0.1.0", &d, [0; 32], [0; 20]) else {
        panic!("two host_irq owners accepted");
    };
    assert!(e.to_string().contains("host_irq"), "{e}");
}

#[test]
fn overlay_reserves_exact_ranges_and_disables_only_owned_instances() {
    let d: Declaration = toml::from_str(
        r#"
log = { sink = "uart0", baudrate = 115200 }
[proc0]
gpio = [22]
i2c1 = { sda = 2, scl = 3 }
[proc1]
gpio = [8, 27]
spi0 = { sck = 11, mosi = 10, miso = 9 }
adc = {}
"#,
    )
    .unwrap();
    let (fdt, note) = apply_declaration(&d, BASE);
    let gpio = fdt.label("rp1_gpio").unwrap();
    assert_eq!(
        fdt.cells(gpio, "gpio-reserved-ranges").unwrap(),
        [2, 2, 8, 4, 14, 2, 22, 1, 27, 1]
    );
    assert_eq!(
        rp1_dt::check::reserved_gpios(&fdt).unwrap(),
        [2, 3, 8, 9, 10, 11, 14, 15, 22, 27].into()
    );
    for label in ["rp1_uart0", "rp1_i2c1", "rp1_spi0", "rp1_adc"] {
        assert!(!fdt.enabled(fdt.label(label).unwrap()), "{label}");
    }
    for label in [
        "rp1_i2c0", "rp1_i2c2", "rp1_i2c3", "rp1_spi1", "rp1_spi3", "rp1_spi5", "rp1_eth",
        "rp1_dma",
    ] {
        assert!(fdt.enabled(fdt.label(label).unwrap()), "{label}");
    }
    assert!(rp1_dt_check(&fdt, &note).is_empty());
    // The RP1 -> Linux interrupt is opt-in: no `host_irq`, no `rp1:irq` node.
    let rp1 = fdt.label("rp1").unwrap();
    assert!(fdt.child(rp1, "rp1-irq@c040108000").is_none());
}

#[test]
fn linux_uart1_keep_preserves_configured_status_and_scmi_clocks() {
    for enabled in [false, true] {
        let base = BASE.replace(
            "rp1_uart1: serial@34000 { status = \"disabled\"; };",
            &format!(
                "rp1_uart1: serial@34000 {{ status = \"{}\"; }};",
                if enabled { "okay" } else { "disabled" }
            ),
        );
        let d = declaration();
        let (fdt, note) = apply_declaration(&d, &base);
        let uart1 = fdt.label("rp1_uart1").unwrap();
        assert_eq!(fdt.enabled(uart1), enabled);
        assert!(
            rp1_dt::check::reserved_gpios(&fdt)
                .unwrap()
                .is_disjoint(&[0, 1].into())
        );
        let clocks = fdt
            .phandle_of(fdt.label("rp1_scmi_clocks").unwrap())
            .unwrap();
        assert_eq!(fdt.cells(uart1, "clocks").unwrap(), [clocks, 1, clocks, 0]);
        assert_ne!(d.linux_resets()[1] & (1 << 27), 0);
        assert!(rp1_dt_check(&fdt, &note).is_empty());
    }
}

#[test]
fn releasing_uart1_reserves_its_pins_and_disables_its_linux_node() {
    let d: Declaration = toml::from_str("[linux]\nkeep={}\n[proc1]\nuart1={tx=0,rx=1}").unwrap();
    let base = BASE.replace(
        "rp1_uart1: serial@34000 { status = \"disabled\"; };",
        "rp1_uart1: serial@34000 { status = \"okay\"; };",
    );
    let (fdt, note) = apply_declaration(&d, &base);
    assert_eq!(rp1_dt::check::reserved_gpios(&fdt).unwrap(), [0, 1].into());
    assert_eq!(
        fdt.cells(fdt.label("rp1_gpio").unwrap(), "gpio-reserved-ranges")
            .unwrap(),
        [0, 2]
    );
    assert!(!fdt.enabled(fdt.label("rp1_uart1").unwrap()));
    assert_eq!(d.linux_resets()[1] & (1 << 27), 0);
    assert!(rp1_dt_check(&fdt, &note).is_empty());
}

#[test]
fn empty_ownership_replaces_base_reservations_but_check_still_rejects_shrinking_them() {
    let base = BASE.replace(
        "#gpio-cells = <2>;",
        "#gpio-cells = <2>; gpio-reserved-ranges = <5 2>;",
    );
    let d = toml::from_str::<Declaration>("").unwrap();
    let (after, note) = apply_declaration(&d, &base);
    assert!(rp1_dt::check::reserved_gpios(&after).unwrap().is_empty());
    assert_eq!(
        after
            .cells(after.label("rp1_gpio").unwrap(), "gpio-reserved-ranges")
            .unwrap(),
        []
    );
    let tmp = tempfile::tempdir().unwrap();
    let before = dtc(
        tmp.path(),
        "before",
        &base
            .replace("@EXTRA_RESERVED@", "")
            .replace("@EXTRA_RP1@", ""),
    );
    let before = rp1_build::fdt::Fdt::parse(&fs::read(before).unwrap()).unwrap();
    let conflicts = rp1_dt::check::check(&before, &after, &note).unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(conflicts[0].contains("[5, 6] back to Linux"));
}

#[test]
fn policy_properties_survive_overlay_application_without_targeting_gpiomem() {
    for on_conflict in ["disable", "refuse"] {
        for gpiomem in ["disable", "keep"] {
            let d: Declaration = toml::from_str(&format!(
                "[linux]\non_conflict='{on_conflict}'\ngpiomem='{gpiomem}'\n[proc0]\ngpio=[22]"
            ))
            .unwrap();
            // A DTB without gpiomem must accept the overlay too.
            for extra in [
                "",
                "gpiomem@d0000 { compatible = \"raspberrypi,gpiomem\"; reg = <0xc0 0x400d0000 0x0 0x30000>; };",
            ] {
                let (fdt, note) = apply_declaration(&d, &BASE.replace("@EXTRA_RP1@", extra));
                let firmware = fdt.find("/rp1-firmware").unwrap();
                assert_eq!(fdt.strings(firmware, "rp1,on-conflict"), [on_conflict]);
                assert_eq!(fdt.strings(firmware, "rp1,gpiomem"), [gpiomem]);
                assert_eq!(fdt.prop(firmware, "rp1,note").unwrap(), note);
                assert_eq!(fdt.cells(firmware, "rp1,abi").unwrap(), [0x304]);
                if let Some(node) = fdt.find("/rp1/gpiomem@d0000") {
                    assert!(fdt.enabled(node)); // T4/T6 apply the policy.
                }
            }
        }
    }
}

/// Conflicts after applying the generated overlay (and then `later` overlays) to the fixture.
fn conflicts(extra_reserved: &str, extra_rp1: &str, later: &[&str]) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let base = BASE
        .replace("@EXTRA_RESERVED@", extra_reserved)
        .replace("@EXTRA_RP1@", extra_rp1);
    let base = dtc(tmp.path(), "base", &base);
    let a = generate("test", "0.1.0", &declaration(), [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    let mut current = tmp.path().join("merged0.dtb");
    overlay::apply(&base, &app, &current).unwrap();
    for (i, src) in later.iter().enumerate() {
        let o = dtc(
            tmp.path(),
            &format!("later{i}"),
            &format!("/dts-v1/;\n/plugin/;\n{src}\n"),
        );
        let next = tmp.path().join(format!("merged{}.dtb", i + 1));
        overlay::apply(&current, &o, &next).unwrap();
        current = next;
    }
    overlay::final_conflicts(&fs::read(&current).unwrap(), &a.note).unwrap()
}

#[test]
fn clean_lab_profile_passes() {
    assert_eq!(conflicts("", "", &[]), Vec::<String>::new());
    // A disabled consumer of an owned pin is not a conflict.
    assert_eq!(
        conflicts(
            "",
            r#"led { pinctrl-0 = <&gpio22>; status = "disabled"; };"#,
            &[]
        ),
        Vec::<String>::new()
    );
}

/// A second enabled node with the name of one of the overlay's UIO mappings would make Linux
/// refuse that name, so no open of the firmware could succeed.
#[test]
fn a_second_node_with_an_overlay_uio_name_is_rejected() {
    // Linux trims the name it reads, so a trailing space still names the same UIO.
    for (name, written) in [
        ("link", "rp1:link"),
        ("header", "rp1:header"),
        ("link", "rp1:link "),
    ] {
        let c = conflicts(
            "",
            "",
            &[&format!(
                r#"/ {{ fragment@0 {{ target-path = "/"; __overlay__ {{ other-uio@1f00500000 {{ compatible = "generic-uio"; linux,uio-name = "{written}"; reg = <0x1f 0x00500000 0x4000>; status = "okay"; }}; }}; }}; }};"#
            )],
        );
        assert!(
            c.iter()
                .any(|c| c.contains(&format!("UIO rp1:{name} must be one"))),
            "{written:?}: {c:?}"
        );
    }
}

/// A missing or disabled overlay UIO node leaves no mapping to open, and another driver maps
/// nothing for rp1-linux.
#[test]
fn an_overlay_uio_node_must_stay_enabled_as_generic_uio() {
    for change in [r#"status = "disabled";"#, r#"compatible = "other-uio";"#] {
        let c = conflicts(
            "",
            "",
            &[&format!(
                r#"/ {{ fragment@0 {{ target-path = "/rp1-link@1f0040c000"; __overlay__ {{ {change} }}; }}; }};"#
            )],
        );
        assert!(
            c.iter().any(|c| c.contains("UIO rp1:link must be one")),
            "{change}: {c:?}"
        );
    }
}

fn regions(count: usize) -> Declaration {
    let mut text = String::from(
        "startup_doorbell=26\n[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true\ndoorbell=27\n",
    );
    for i in 0..count {
        text += &format!(
            "[[shm]]\nname='r{i}'\nkind='ring'\ncore='proc1'\nmessage='u32'\ndirection='linux-to-rp1'\ndepth=1\n"
        );
    }
    let mut d: Declaration = toml::from_str(&text).unwrap();
    d.types
        .insert("u32".into(), rp1_build::metadata::TypeInfo::of::<u32>());
    d
}

const SHM_NODE: &str = "/rp1-shm@22010000";

/// One node covers all regions: it starts after the header and ends with the last region.
#[test]
fn one_uio_node_covers_every_region() {
    for count in [0, 1, 2, 32] {
        let (tree, bytes) = apply_declaration(&regions(count), BASE);
        assert_eq!(rp1_dt_check(&tree, &bytes), Vec::<String>::new(), "{count}");
        let note = rp1_proto::note::Note::parse(&bytes).unwrap();
        let ends: Vec<u64> = note
            .records()
            .map(Result::unwrap)
            .filter(|r| r.kind == rp1_proto::note::SHM_REGION)
            .map(|r| rp1_proto::note::ShmRegion::parse(r.value).unwrap())
            .map(|r| u64::from(r.ddr_offset + r.ddr_len))
            .collect();
        assert_eq!(ends.len(), count);
        let Some(end) = ends.last() else {
            assert!(tree.find(SHM_NODE).is_none());
            continue;
        };
        let node = tree.find(SHM_NODE).unwrap();
        assert_eq!(tree.strings(node, "compatible"), ["generic-uio"]);
        assert_eq!(tree.strings(node, "linux,uio-name"), ["rp1:shm"]);
        assert_eq!(tree.reg(node).unwrap(), [(0x2201_0000, end - 0x1_0000)]);
    }
}

#[test]
fn the_shared_memory_node_must_be_one_enabled_exact_node() {
    let (tree, bytes) = apply_declaration(&regions(2), BASE);
    let node = tree.find(SHM_NODE).unwrap();
    let reg = |start: u32, len: u32| [0, start, len].map(u32::to_be_bytes).concat();
    let (_, len) = tree.reg(node).unwrap()[0];
    let len = u32::try_from(len).unwrap();
    for (property, value) in [
        ("status", b"disabled\0".to_vec()),
        ("compatible", b"other-uio\0".to_vec()),
        ("linux,uio-name", b"rp1:r0\0".to_vec()),
        ("reg", reg(0x2200_0000, len)),
        ("reg", reg(0x2201_0000, len - 0x1_0000)),
        ("reg", reg(0x2201_0000, len + 0x1_0000)),
    ] {
        let mut bad = tree.clone();
        bad.set_prop(node, property, value.clone());
        let errors = rp1_dt_check(&bad, &bytes);
        assert_eq!(errors.len(), 1, "{property} {value:x?}: {errors:?}");
        assert!(errors[0].contains("UIO rp1:shm must be one"), "{errors:?}");
    }
    let second = r#"/ { other-uio@22010000 { compatible = "generic-uio"; linux,uio-name = "rp1:shm"; reg = <0 0x22010000 0x20000>; }; };"#;
    let (twice, bytes) = apply_declaration(&regions(2), &format!("{BASE}\n{second}"));
    let errors = rp1_dt_check(&twice, &bytes);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("UIO rp1:shm must be one"), "{errors:?}");
    // The same `reg` below a bus, whose `ranges` could move it.
    let mut nested = tree.clone();
    let bus = nested.child_or_add(0, "bus");
    for (cells, count) in [("#address-cells", 2u32), ("#size-cells", 1)] {
        nested.set_prop(bus, cells, count.to_be_bytes().into());
    }
    nested.nodes[0].children.retain(|&n| n != node);
    nested.nodes[bus].children.push(node);
    nested.nodes[node].parent = Some(bus);
    assert_eq!(nested.reg(node).unwrap(), tree.reg(node).unwrap());
    let errors = rp1_dt_check(&nested, &bytes);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("UIO rp1:shm must be one"), "{errors:?}");
    let (stray, bytes) = apply_declaration(&regions(0), &format!("{BASE}\n{second}"));
    assert_eq!(
        rp1_dt_check(&stray, &bytes),
        ["unexpected UIO rp1:shm without a region"]
    );
}

/// The loader's merge drops a DMA-disable list that an earlier overlay left in
/// `/rp1-firmware`, so an empty `dma_disable` list (no property in the overlay) leaves none.
#[test]
fn an_empty_dma_disable_list_does_not_inherit_an_earlier_one() {
    let tmp = tempfile::tempdir().unwrap();
    let earlier = r#"/ { rp1-firmware { rp1,allow-dma-disable = "/capture"; }; };"#;
    let source = format!("{BASE}\n{earlier}\n")
        .replace("@EXTRA_RESERVED@", "")
        .replace("@EXTRA_RP1@", "");
    let base = fs::read(dtc(tmp.path(), "base", &source)).unwrap();
    let a = generate("test", "0.1.0", &declaration(), [0; 32], [0; 20]).unwrap();
    assert!(!a.dts.contains("rp1,allow-dma-disable"));
    let app = fs::read(dtc(tmp.path(), "app", &a.dts)).unwrap();
    let mut fdt = rp1_dt::fdt::Fdt::parse(&base).unwrap();
    rp1_dt::overlay::apply_firmware(&mut fdt, &app).unwrap();
    let firmware = fdt.find("/rp1-firmware").unwrap();
    assert_eq!(fdt.prop(firmware, "rp1,allow-dma-disable"), None);
}

#[test]
fn only_the_current_image_can_authorize_disabling_a_dma_consumer() {
    use rp1_dt::check::{Plan, enforce};

    let tmp = tempfile::tempdir().unwrap();
    let earlier = r#"
        &rp1_dma { #dma-cells = <1>; };
        / {
            rp1-firmware { rp1,allow-dma-disable = "/capture"; };
            capture { dmas = <&rp1_dma 7>; };
        };"#;
    let source = format!("{BASE}\n{earlier}\n")
        .replace("@EXTRA_RESERVED@", "")
        .replace("@EXTRA_RP1@", "");
    let base = fs::read(dtc(tmp.path(), "base", &source)).unwrap();
    let before = rp1_dt::fdt::Fdt::parse(&base).unwrap();
    let mut d: Declaration = toml::from_str("[proc1]\ndma={channels=[0,2]}").unwrap();
    for authorized in [false, true] {
        if authorized {
            d.linux.dma_disable.push("/capture".into());
        }
        let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
        let app = fs::read(dtc(tmp.path(), "app", &a.dts)).unwrap();
        let mut after = before.clone();
        rp1_dt::overlay::apply_firmware(&mut after, &app).unwrap();
        let (_, plan) = enforce(&before, &mut after, &a.note).unwrap();
        let consumer = after.find("/capture").unwrap();
        if authorized {
            assert!(
                matches!(plan, Plan::Disable(nodes) if nodes.iter().any(|n| n.path == "/capture"))
            );
            assert!(!after.enabled(consumer));
            assert!(after.prop(consumer, "rp1,loader-disabled").is_some());
        } else {
            assert!(matches!(
                plan, Plan::Refuse(why) if why.iter().any(|s|
                    s.contains("/capture") && s.contains("not listed for disable"))
            ));
            assert!(after.enabled(consumer));
        }
    }
}

#[test]
fn gpio_hog_on_reserved_line_is_rejected() {
    // GPIO 28..53 are Linux's (stock hog on 46, PWR LED on 44): no conflict.
    assert!(conflicts("", "", &[]).is_empty());
    // A hog or consumer on an RP1-owned pin is caught.
    let c = conflicts(
        "",
        "",
        &[r#"&rp1_gpio { bad_hog { gpio-hog; gpios = <22 0>; output-high; }; };"#],
    );
    assert!(c.iter().any(|c| c.contains("GPIO22")), "{c:?}");
    let c = conflicts("", "", &[r#"&led_pwr { gpios = <&rp1_gpio 27 1>; };"#]);
    assert!(c.iter().any(|c| c.contains("GPIO27")), "{c:?}");
    // GPIO0/1 and undeclared header GPIO5/6 stay Linux's.
    let c = conflicts(
        "",
        r#"user01 { gpios = <&rp1_gpio 0 0 &rp1_gpio 1 0 &rp1_gpio 5 0 &rp1_gpio 6 0>; };"#,
        &[],
    );
    assert!(c.is_empty(), "{c:?}");
}

#[test]
fn enabled_pinctrl_on_owned_pin_is_rejected() {
    // The review's counterexample: GPIO22 is RP1's, an enabled Linux node selects its group,
    // and gpio-reserved-ranges is unchanged.
    let c = conflicts("", r#"led { pinctrl-0 = <&gpio22>; };"#, &[]);
    assert!(c.iter().any(|c| c.contains("GPIO22")), "{c:?}");
    // pinctrl-1 (another state) counts too; the SoC bank's "gpio22" does not.
    let c = conflicts("", r#"led { pinctrl-1 = <&gpio22>; };"#, &[]);
    assert_eq!(c.len(), 1, "{c:?}");
}

#[test]
fn owned_block_or_clocks_re_enabled_by_a_later_overlay_are_rejected() {
    let c = conflicts("", "", &[r#"&rp1_uart0 { status = "okay"; };"#]);
    assert!(c.iter().any(|c| c.contains("rp1_uart0")), "{c:?}");
    let c = conflicts("", "", &[r#"&rp1_clocks { status = "okay"; };"#]);
    assert!(c.iter().any(|c| c.contains("rp1_clocks")), "{c:?}");
    let c = conflicts(
        "",
        "",
        &[
            r#"/ { fragment@0 { target-path = "/rp1-firmware"; __overlay__ { rp1,note = [00]; }; }; };"#,
        ],
    );
    assert!(c.iter().any(|c| c.contains("rp1,note")), "{c:?}");
}

#[test]
fn i2c_overlay_and_later_linux_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let mut d = declaration();
    d.proc0.instances.insert(
        "i2c1".into(),
        Instance::I2c(I2cPins {
            sda: Some(2),
            scl: Some(3),
        }),
    );
    let base = dtc(
        tmp.path(),
        "base",
        &BASE
            .replace("@EXTRA_RESERVED@", "")
            .replace("@EXTRA_RP1@", "")
            .replace(
                r#"rp1_i2c1: i2c@74000 { status = "disabled"; };"#,
                r#"rp1_i2c1: i2c@74000 { status = "okay"; };"#,
            ),
    );
    let a = generate("i2c", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    let merged = tmp.path().join("merged.dtb");
    overlay::apply(&base, &app, &merged).unwrap();
    let mut fdt = rp1_build::fdt::Fdt::parse(&fs::read(&merged).unwrap()).unwrap();
    assert!(rp1_dt_check(&fdt, &a.note).is_empty());
    assert!(
        rp1_build::overlay::reserved_gpios(&merged)
            .unwrap()
            .is_superset(&[2, 3].into())
    );
    let i2c = fdt.label("rp1_i2c1").unwrap();
    fdt.set_prop(i2c, "status", b"okay\0".to_vec());
    let bad = rp1_dt_check(&fdt, &a.note);
    assert!(bad.iter().any(|c| c.contains("rp1_i2c1")), "{bad:?}");
}

#[test]
fn adc_overlay_and_later_linux_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let mut d = declaration();
    d.proc0.instances.insert("adc".into(), Instance::Adc {});
    let base = dtc(
        tmp.path(),
        "base",
        &BASE
            .replace("@EXTRA_RESERVED@", "")
            .replace("@EXTRA_RP1@", "")
            .replace("rp1_adc: adc { };", r#"rp1_adc: adc { status = "okay"; };"#),
    );
    let a = generate("adc", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    let merged = tmp.path().join("merged.dtb");
    overlay::apply(&base, &app, &merged).unwrap();
    let mut fdt = rp1_build::fdt::Fdt::parse(&fs::read(&merged).unwrap()).unwrap();
    assert!(rp1_dt_check(&fdt, &a.note).is_empty());
    let adc = fdt.label("rp1_adc").unwrap();
    assert!(!fdt.enabled(adc));
    fdt.set_prop(adc, "status", b"okay\0".to_vec());
    let bad = rp1_dt_check(&fdt, &a.note);
    assert!(bad.iter().any(|c| c.contains("rp1_adc")), "{bad:?}");
}

#[test]
fn spi_overlay_and_later_linux_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let mut d = declaration();
    d.proc1.instances.insert(
        "spi0".into(),
        Instance::Spi(SpiPins {
            sck: Some(11),
            mosi: Some(10),
            miso: Some(9),
        }),
    );
    let base = dtc(
        tmp.path(),
        "base",
        &BASE
            .replace("@EXTRA_RESERVED@", "")
            .replace("@EXTRA_RP1@", "")
            .replace(
                "rp1_spi0: spi0 { };",
                r#"rp1_spi0: spi0 { status = "okay"; };"#,
            ),
    );
    let a = generate("spi", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    let merged = tmp.path().join("merged.dtb");
    overlay::apply(&base, &app, &merged).unwrap();
    let mut fdt = rp1_build::fdt::Fdt::parse(&fs::read(&merged).unwrap()).unwrap();
    assert!(rp1_dt_check(&fdt, &a.note).is_empty());
    let spi = fdt.label("rp1_spi0").unwrap();
    assert!(!fdt.enabled(spi));
    assert!(fdt.enabled(fdt.label("rp1_spi1").unwrap()));
    fdt.set_prop(spi, "status", b"okay\0".to_vec());
    let bad = rp1_dt_check(&fdt, &a.note);
    assert!(bad.iter().any(|c| c.contains("rp1_spi0")), "{bad:?}");
}

fn rp1_dt_check(fdt: &rp1_build::fdt::Fdt, note: &[u8]) -> Vec<String> {
    overlay::final_conflicts(&fdt.to_bytes(), note).unwrap()
}

#[test]
fn reservation_overlap_is_rejected() {
    let c = conflicts(
        "vring@220f0000 { reg = <0 0x220f0000 0x4000>; no-map; };",
        "",
        &[],
    );
    assert!(c.iter().any(|c| c.contains("overlaps")), "{c:?}");
    // A disabled reservation is ignored by Linux.
    assert!(
        conflicts(
            r#"vring@220f0000 { reg = <0 0x220f0000 0x4000>; status = "disabled"; };"#,
            "",
            &[]
        )
        .is_empty()
    );
    // Shrinking the reservation under the note is rejected.
    let c = conflicts(
        "",
        "",
        &[
            r#"/ { fragment@0 { target-path = "/reserved-memory/rp1-shm@22000000"; __overlay__ { reg = <0 0x22000000 0x10000>; }; }; };"#,
        ],
    );
    assert!(c.iter().any(|c| c.contains("rp1-shm")), "{c:?}");
}

#[test]
fn board_hogs_stay() {
    let tmp = tempfile::tempdir().unwrap();
    let base = BASE
        .replace("@EXTRA_RESERVED@", "")
        .replace("@EXTRA_RP1@", "");
    let base = dtc(tmp.path(), "base", &base);
    let a = generate("test", "0.1.0", &declaration(), [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    let merged = tmp.path().join("merged.dtb");
    overlay::apply(&base, &app, &merged).unwrap();
    let fdt = rp1_build::fdt::Fdt::parse(&fs::read(&merged).unwrap()).unwrap();
    let hog = fdt
        .child(fdt.label("rp1_gpio").unwrap(), "micclk1_hog")
        .unwrap();
    // GPIO46 is a board line Linux keeps: the stock hog is untouched.
    assert!(fdt.enabled(hog));
}

/// T5/E6: what rp1boot would do on `source` (the fixture plus `extra` appended at the root).
fn predict(d: &Declaration, extra_rp1: &str, extra_root: &str) -> overlay::BootPrediction {
    let tmp = tempfile::tempdir().unwrap();
    let base = dtc(
        tmp.path(),
        "base",
        &format!(
            "{}\n{extra_root}\n",
            BASE.replace("@EXTRA_RESERVED@", "")
                .replace("@EXTRA_RP1@", extra_rp1)
        ),
    );
    let a = generate("test", "0.1.0", d, [0; 32], [0; 20]).unwrap();
    let app = dtc(tmp.path(), "app", &a.dts);
    overlay::predict_boot(&fs::read(base).unwrap(), &fs::read(app).unwrap(), &a.note).unwrap()
}

const GPIOMEM: &str = r#"/ { gpiomem@c0400d0000 { compatible = "raspberrypi,gpiomem"; reg = <0xc0 0x400d0000 0x30000>; }; };"#;

#[test]
fn prediction_clean_board_passes_and_gpiomem_policy_is_reported_without_failing() {
    let p = predict(&declaration(), "", "");
    assert_eq!(p.plan, rp1_dt::check::Plan::Disable(Vec::new()));
    assert!(p.report().is_empty());
    assert_eq!(p.verdict(false), Ok(()));

    let p = predict(&declaration(), "", GPIOMEM);
    let report = p.report();
    assert_eq!(report.len(), 1, "{report:?}");
    assert!(report[0].contains("/gpiomem@c0400d0000"), "{report:?}");
    assert!(report[0].contains("gpiomem policy"), "{report:?}");
    assert_eq!(p.conflict_disables(), 0);
    assert_eq!(p.verdict(false), Ok(()));

    // gpiomem = "keep" leaves it alone.
    let mut d = declaration();
    d.linux.gpiomem = rp1_build::board::Gpiomem::Keep;
    assert!(predict(&d, "", GPIOMEM).report().is_empty());
}

#[test]
fn prediction_conflict_fails_by_default_and_warns_when_allowed() {
    // An enabled Linux node configures the RP1-owned GPIO22 through pinctrl.
    let p = predict(
        &declaration(),
        r#"led { pinctrl-0 = <&gpio22>; };"#,
        GPIOMEM,
    );
    assert_eq!(p.conflict_disables(), 1);
    let report = p.report();
    assert_eq!(report.len(), 2, "{report:?}");
    assert!(
        report
            .iter()
            .any(|l| l.contains("/rp1/led") && l.contains("GPIO22") && !l.contains("policy")),
        "{report:?}"
    );
    let e = p.verdict(false).unwrap_err();
    assert!(e.contains("would disable 1 Linux node"), "{e}");
    assert!(e.contains("/rp1/led"), "{e}");
    assert_eq!(p.verdict(true), Ok(()));
}

#[test]
fn prediction_refusals_fail_even_when_disables_are_allowed() {
    // The console uses the conflicting node: protected, so rp1boot refuses.
    let p = predict(
        &declaration(),
        r#"console: led { pinctrl-0 = <&gpio22>; };"#,
        r#"/ { chosen { stdout-path = "/rp1/led"; }; };"#,
    );
    assert!(matches!(p.plan, rp1_dt::check::Plan::Refuse(_)), "{p:?}");
    let e = p.verdict(true).unwrap_err();
    assert!(e.contains("refuse") && e.contains("console"), "{e}");

    // on_conflict = "refuse" in the declaration.
    let d: Declaration =
        toml::from_str("[linux]\non_conflict='refuse'\n[proc0]\ngpio=[22]").unwrap();
    let p = predict(&d, r#"led { pinctrl-0 = <&gpio22>; };"#, "");
    assert_eq!(p.policy.on_conflict, rp1_dt::check::OnConflict::Refuse);
    let e = p.verdict(true).unwrap_err();
    assert!(e.contains("on_conflict=refuse"), "{e}");
}

#[test]
fn prediction_refuses_an_enabled_poc_openamp_node() {
    // Otherwise clean board DT plus the retired PoC base DT's OpenAMP bus.
    let p = predict(
        &declaration(),
        "",
        r#"/ { openamp-address-space { compatible = "simple-bus"; }; };"#,
    );
    assert!(
        matches!(&p.plan, rp1_dt::check::Plan::Refuse(why)
            if why.len() == 1 && why[0].starts_with("/openamp-address-space is enabled")),
        "{p:?}"
    );
    let e = p.verdict(true).unwrap_err();
    assert!(e.contains("/openamp-address-space"), "{e}");

    // A disabled node passes, as does the stock DT without one.
    for extra_root in [
        r#"/ { openamp-address-space { status = "disabled"; }; };"#,
        "",
    ] {
        let p = predict(&declaration(), "", extra_root);
        assert_eq!(p.plan, rp1_dt::check::Plan::Disable(Vec::new()), "{p:?}");
        assert_eq!(p.verdict(false), Ok(()));
    }
}

#[test]
fn board_dtb_check_names_the_file_and_fails_on_conflicts_only() {
    let tmp = tempfile::tempdir().unwrap();
    let d = declaration();
    let a = generate("test", "0.1.0", &d, [0; 32], [0; 20]).unwrap();
    let app = fs::read(dtc(tmp.path(), "app", &a.dts)).unwrap();
    let board = |name: &str, extra_rp1: &str| {
        dtc(
            tmp.path(),
            name,
            &format!(
                "{}\n{GPIOMEM}\n",
                BASE.replace("@EXTRA_RESERVED@", "")
                    .replace("@EXTRA_RP1@", extra_rp1)
            ),
        )
    };
    let clean = board("clean", "");
    let p = overlay::board_dtb_check(&clean, &app, &a.note).unwrap();
    assert_eq!(p.report().len(), 1); // gpiomem policy only
    let bad = board("bad", r#"led { pinctrl-0 = <&gpio22>; };"#);
    let e = overlay::board_dtb_check(&bad, &app, &a.note)
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with("RP1_BOARD_DTB ") && e.contains("bad.dtb"),
        "{e}"
    );
    assert!(e.contains("GPIO22"), "{e}");
    let missing = tmp.path().join("missing.dtb");
    assert!(overlay::board_dtb_check(&missing, &app, &a.note).is_err());
}

#[test]
fn prediction_rejects_a_dtb_taken_after_rp1boot() {
    // /sys/firmware/fdt from a previous boot has /rp1-firmware and the disables.
    let tmp = tempfile::tempdir().unwrap();
    let source = BASE
        .replace("@EXTRA_RESERVED@", "")
        .replace("@EXTRA_RP1@", "");
    let after = format!("{source}\n/ {{ rp1-firmware {{ }}; }};\n");
    let a = generate("test", "0.1.0", &declaration(), [0; 32], [0; 20]).unwrap();
    let app = fs::read(dtc(tmp.path(), "app", &a.dts)).unwrap();
    let clean = fs::read(dtc(tmp.path(), "clean", &source)).unwrap();
    assert!(overlay::predict_boot(&clean, &app, &a.note).is_ok());
    let taken = fs::read(dtc(tmp.path(), "taken", &after)).unwrap();
    let e = overlay::predict_boot(&taken, &app, &a.note)
        .unwrap_err()
        .to_string();
    assert!(e.contains("already has /rp1-firmware"), "{e}");
    assert!(e.contains("fdtoverlay"), "{e}");
}

#[test]
fn dma_subset_claims_the_linux_provider_and_requires_consumer_opt_in() {
    use rp1_dt::check::{Plan, Policy, apply_plan, resolve};
    let d: Declaration = toml::from_str("[proc1]\ndma={channels=[0,2]}").unwrap();
    let base = BASE
        .replace("rp1_dma: dma { };", "rp1_dma: dma { #dma-cells = <1>; };")
        .replace("@EXTRA_RP1@", "optional-dma { dmas = <&rp1_dma 7>; };");
    let (after, note) = apply_declaration(&d, &base);
    assert!(!after.enabled(after.label("rp1_dma").unwrap()));
    let consumer = "/rp1/optional-dma";
    assert!(after.enabled(after.find(consumer).unwrap()));
    let policy = Policy::from_fdt(&after).unwrap();
    assert!(matches!(
        resolve(&after, &note, policy).unwrap(),
        Plan::Refuse(why) if why.iter().any(|s| s.contains(consumer) && s.contains("dmas"))
    ));

    let mut d = d;
    d.linux.dma_disable.push(consumer.into());
    let (before, note) = apply_declaration(&d, &base);
    let plan = resolve(&before, &note, policy).unwrap();
    assert!(matches!(&plan, Plan::Disable(nodes) if nodes.iter().any(|n| n.path == consumer)));
    let mut after = before.clone();
    apply_plan(&before, &mut after, &note, policy, &plan).unwrap();
    assert!(!after.enabled(after.find(consumer).unwrap()));

    let base = base.replace("optional-dma {", "rp1_csi0: optional-dma {");
    let (after, note) = apply_declaration(&d, &base);
    assert!(matches!(
        resolve(&after, &note, policy).unwrap(),
        Plan::Refuse(why) if why.iter().any(|s| s.contains("protected"))
    ));
}

#[test]
fn link_overlay_requires_matching_abi_and_irq_route() {
    let d: Declaration =
        toml::from_str("schema=4\nstartup_doorbell=26\n[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true\ndoorbell=27")
            .unwrap();
    let (fdt, note) = apply_declaration(&d, BASE);
    assert_eq!(rp1_dt_check(&fdt, &note), Vec::<String>::new());
    let fw = fdt.find("/rp1-firmware").unwrap();
    let irq = fdt
        .child(fdt.label("rp1").unwrap(), "rp1-irq@c040108000")
        .unwrap();
    assert_eq!(fdt.cells(fw, "rp1,abi").unwrap(), [0x304]);
    assert_eq!(fdt.prop(fw, "rp1,note"), Some(note.as_slice()));

    let mut wrong_abi = fdt.clone();
    wrong_abi.set_prop(fw, "rp1,abi", 2u32.to_be_bytes().to_vec());
    assert!(
        rp1_dt_check(&wrong_abi, &note)
            .iter()
            .any(|e| e.contains("rp1,abi"))
    );
    let mut wrong_irq = fdt.clone();
    wrong_irq.set_prop(irq, "interrupts", [0, 0, 0, 58, 0, 0, 0, 1].to_vec());
    assert!(
        rp1_dt_check(&wrong_irq, &note)
            .iter()
            .any(|e| e.contains("MSI-X vector 29"))
    );
}

#[test]
fn pio_final_tree_enforces_direct_control() {
    use rp1_dt::check::{Plan, Policy, resolve};

    let d: Declaration = toml::from_str("[proc1]\npio={sms=[0],pins=[12,13,22,23]}").unwrap();
    let source = BASE
        .replace("rp1_dma: dma { };", "rp1_dma: dma { #dma-cells = <1>; };")
        .replace(
            "@EXTRA_RP1@",
            r#"
            rp1-client { status = "disabled"; compatible = "raspberrypi,pwm-pio-rp1"; };
            ws2812-client { status = "disabled"; compatible = "raspberrypi,ws2812-pio-rp1"; };
            unnamed-client { status = "disabled"; firmware = <&rp1_firmware>; };
            dma-client { status = "disabled"; dmas = <&rp1_dma 56>; };
            irq-client { status = "disabled"; interrupts = <50 4>; };
            gpio-client { status = "disabled"; reset-gpios = <&rp1_gpio 12 0>; };
        "#,
        );
    let (fdt, note) = apply_declaration(&d, &source);
    assert!(rp1_dt_check(&fdt, &note).is_empty());
    assert_eq!(
        rp1_dt::check::reserved_gpios(&fdt)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [12, 13, 22, 23]
    );
    for (path, message) in [
        ("/rp1_firmware", "stock RP1 firmware"),
        ("/rp1/sram@400000/shmem@ff00", "stock RP1 firmware"),
        ("/rp1/rp1-client", "PIO client"),
        ("/rp1/ws2812-client", "PIO client"),
        ("/rp1/unnamed-client", "PIO client"),
        ("/rp1/dma-client", "PIO DREQ 56"),
        ("/rp1/irq-client", "PIO IRQ 50"),
        ("/rp1/gpio-client", "GPIO12"),
        ("/rp1/pio", "RP1-owned block rp1_pio"),
    ] {
        let mut changed = fdt.clone();
        let node = changed.find(path).unwrap();
        changed.set_prop(node, "status", b"okay\0".to_vec());
        let conflicts = rp1_dt_check(&changed, &note);
        assert!(
            conflicts.iter().any(|c| c.contains(message)),
            "{conflicts:?}"
        );
        let plan = resolve(&changed, &note, Policy::default()).unwrap();
        if matches!(path, "/rp1/pio" | "/rp1/gpio-client") {
            assert!(
                matches!(plan, Plan::Disable(ref nodes) if nodes.iter().any(|n| n.path == path)),
                "{plan:?}"
            );
        } else {
            assert!(matches!(plan, Plan::Refuse(_)), "{plan:?}");
        }
    }

    let mut changed = fdt.clone();
    let gpio = changed.label("rp1_gpio").unwrap();
    changed.set_prop(
        gpio,
        "gpio-reserved-ranges",
        [12u32, 2, 22, 1]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect(),
    );
    assert!(
        rp1_dt_check(&changed, &note)
            .iter()
            .any(|c| c.contains("GPIO23 is not"))
    );
}

#[test]
fn pio_disables_rp1_gpiomem_without_pin_claims() {
    use rp1_dt::check::{Plan, Policy, apply_plan, resolve};

    let d: Declaration =
        toml::from_str("[linux]\non_conflict='refuse'\ngpiomem='disable'\n[proc1]\npio={sms=[0]}")
            .unwrap();
    let source = format!(
        "{BASE}\n{GPIOMEM}\n/ {{ gpiomem@1000 {{ compatible = \"raspberrypi,gpiomem\"; reg = <0 0x1000 0x1000>; }}; }};"
    );
    let (mut fdt, note) = apply_declaration(&d, &source);
    assert!(rp1_dt::check::reserved_gpios(&fdt).unwrap().is_empty());
    let rp1_gpiomem = fdt.find("/gpiomem@c0400d0000").unwrap();
    let other_gpiomem = fdt.find("/gpiomem@1000").unwrap();
    assert!(fdt.enabled(rp1_gpiomem) && fdt.enabled(other_gpiomem));
    let policy = Policy::from_fdt(&fdt).unwrap();
    let plan = resolve(&fdt, &note, policy).unwrap();
    assert!(matches!(&plan, Plan::Disable(nodes)
        if nodes.len() == 1 && nodes[0].policy_only && nodes[0].path == "/gpiomem@c0400d0000"));
    apply_plan(&fdt.clone(), &mut fdt, &note, policy, &plan).unwrap();
    assert!(!fdt.enabled(rp1_gpiomem));
    assert!(fdt.enabled(other_gpiomem));
}

#[test]
fn pio_stays_protected_without_a_pio_claim() {
    use rp1_dt::check::{Plan, Policy, resolve};

    let d: Declaration = toml::from_str("[proc0]\ngpio=[12]").unwrap();
    let source = BASE.replace(
        "rp1_pio: pio { };",
        "rp1_pio: pio { gpios = <&rp1_gpio 12 0>; };",
    );
    let (fdt, note) = apply_declaration(&d, &source);
    assert!(rp1_dt_check(&fdt, &note).is_empty());
    let mut conflict = fdt;
    let pio = conflict.label("rp1_pio").unwrap();
    conflict.set_prop(pio, "status", b"okay\0".to_vec());
    let Plan::Refuse(reasons) = resolve(&conflict, &note, Policy::default()).unwrap() else {
        panic!("stock PIO must remain protected");
    };
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("protected: board Linux block rp1_pio"))
    );
}

#[test]
fn doorbell_mapping_and_reservations_follow_link_routes() {
    let path = "/rp1-doorbell@1f000d0000";
    let (plain, bytes) = apply_declaration(&declaration(), BASE);
    assert!(plain.find(path).is_none());
    assert!(rp1_dt_check(&plain, &bytes).is_empty());
    let spurious = conflicts(
        "",
        "",
        &[
            r#"/ { fragment@0 { target-path = "/"; __overlay__ { rp1-doorbell@1f000d0000 { compatible = "generic-uio"; linux,uio-name = "rp1:doorbell"; reg = <0x1f 0xd0000 0x4000>; }; }; }; };"#,
        ],
    );
    assert_eq!(spurious.len(), 1, "{spurious:?}");
    assert!(spurious[0].contains("rp1:doorbell"));

    // An endpoint route alone needs the doorbell mapping even without a startup pin.
    let route: Declaration = toml::from_str("[proc1]\ndoorbell=27").unwrap();
    let (mut tree, bytes) = apply_declaration(&route, BASE);
    let node = tree.find(path).unwrap();
    assert!(rp1_dt_check(&tree, &bytes).is_empty());
    tree.set_prop(node, "status", b"disabled\0".to_vec());
    let errors = rp1_dt_check(&tree, &bytes);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("rp1:doorbell"));

    for endpoint in ["", "doorbell=27"] {
        let d: Declaration = toml::from_str(&format!(
            "startup_doorbell=26\n[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true\n{endpoint}"
        ))
        .unwrap();
        let (tree, bytes) = apply_declaration(&d, BASE);
        let node = tree.find(path).unwrap();
        let gpio = tree.label("rp1_gpio").unwrap();
        assert!(rp1_dt_check(&tree, &bytes).is_empty());
        for (property, value) in [("status", b"disabled\0".to_vec()), ("reg", vec![0; 12])] {
            let mut bad = tree.clone();
            bad.set_prop(node, property, value);
            let errors = rp1_dt_check(&bad, &bytes);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].contains("rp1:doorbell"));
        }
        let pins = rp1_dt::check::reserved_gpios(&tree).unwrap();
        for pin in 26..=if endpoint.is_empty() { 26 } else { 27 } {
            assert!(pins.contains(&pin));
            let mut bad = tree.clone();
            let value = pins
                .iter()
                .filter(|&&p| p != pin)
                .flat_map(|&p| [p, 1])
                .flat_map(u32::to_be_bytes)
                .collect();
            bad.set_prop(gpio, "gpio-reserved-ranges", value);
            let errors = rp1_dt_check(&bad, &bytes);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].contains(&pin.to_string()), "{errors:?}");
        }
        let second = r#"/ { other-uio@1f00500000 { compatible = "generic-uio"; linux,uio-name = "rp1:doorbell"; reg = <0x1f 0x00500000 0x4000>; }; };"#;
        let (twice, bytes) = apply_declaration(&d, &format!("{BASE}\n{second}"));
        let errors = rp1_dt_check(&twice, &bytes);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("UIO rp1:doorbell must be one"));
        if !endpoint.is_empty() {
            // A route on a pin that OWNERSHIP does not claim still needs its reservation.
            use rp1_proto::note;
            let parsed = note::Note::parse(&bytes).unwrap();
            let record = parsed.get(note::LINK).unwrap();
            let at = record.value.as_ptr() as usize - bytes.as_ptr() as usize;
            let mut link = note::LinkV2::parse(record).unwrap();
            link.cores[1].route = note::Route::IoBank0 { bit: 25 };
            let mut moved = bytes.clone();
            moved[at..at + note::LinkV2::LEN].copy_from_slice(&link.encode());
            let crc = note::crc32(&moved[32..]).to_le_bytes();
            moved[20..24].copy_from_slice(&crc);
            let mut routed = tree.clone();
            routed.set_prop(
                tree.find("/rp1-firmware").unwrap(),
                "rp1,note",
                moved.clone(),
            );
            assert_eq!(
                rp1_dt_check(&routed, &moved),
                ["doorbell GPIO25 is not in gpio-reserved-ranges"]
            );
        }
    }
}
