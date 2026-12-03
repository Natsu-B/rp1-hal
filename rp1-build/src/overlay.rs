use crate::{
    Result,
    metadata::{Declaration, ShmLayout},
};
use std::{path::Path, process::Command};

pub fn compile(source: &Path, destination: &Path) -> Result<()> {
    let output = Command::new(std::env::var_os("RP1_DTC").unwrap_or_else(|| "dtc".into()))
        .args(["-@", "-I", "dts", "-O", "dtb", "-o"])
        .arg(destination)
        .arg(source)
        .output()?;
    if !output.status.success() {
        return Err(format!("dtc failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(())
}
/// udev rules of the UIO nodes the overlay creates: `group` may use them all, and the nodes
/// Linux only reads cannot be opened for writing. udev applies every matching line in order,
/// so the second line replaces only the mode. `group` is checked as in the declaration.
pub fn udev_rules(group: &str) -> Result<String> {
    if !crate::metadata::valid_uio_group(group) {
        return Err("invalid UIO group".into());
    }
    let read_only = rp1_proto::uio::READ_ONLY.map(|name| format!("rp1:{name}"));
    Ok(format!(
        "SUBSYSTEM==\"uio\", ATTR{{name}}==\"rp1:*\", GROUP=\"{group}\", MODE=\"0660\"\n\
         SUBSYSTEM==\"uio\", ATTR{{name}}==\"{}\", MODE=\"0440\"\n",
        read_only.join("|")
    ))
}

pub fn apply(base: &Path, overlay: &Path, destination: &Path) -> Result<()> {
    if base == destination {
        return Err("base DTB must remain read-only; choose another output".into());
    }
    let output = Command::new("fdtoverlay")
        .arg("-i")
        .arg(base)
        .arg("-o")
        .arg(destination)
        .arg(overlay)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "fdtoverlay failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}
/// RP1 GPIO numbers that `dtb` withholds from Linux (`gpio-reserved-ranges` of the node
/// labelled `rp1_gpio`).
pub fn reserved_gpios(dtb: &Path) -> Result<std::collections::BTreeSet<u32>> {
    Ok(rp1_dt::check::reserved_gpios(&rp1_dt::fdt::Fdt::parse(
        &std::fs::read(dtb)?,
    )?)?)
}

/// Stock-enabled RP1 nodes that need the stock RP1 firmware's mailbox service (`rp1_firmware`),
/// which rp1-hal does not implement (disabled when RP1 is the clock authority).
pub const BOARD_NEEDS_STOCK_FIRMWARE: &[&str] = &[rp1_proto::board::PIO_LABEL];
/// Consumers of RP1 clocks and the SCMI clock IDs (rp1_hal::scmi::id) for each `clocks` cell, in
/// the stock order (DOC: bcm2712-rpi-cm5 DT / rp1.dtsi). Nodes whose clocks rp1-hal does not serve
/// (csi, dsi, vec, dpi, mmc: video PLL, MIPI and SDIO clocks) keep `&rp1_clocks` and cannot probe.
pub const BOARD_SCMI_CONSUMERS: &[(&str, &[u32])] = &[
    // pclk, hclk = clk_sys; tsu_clk = clk_eth_tsu; tx_clk = clk_eth.
    ("rp1_eth", &[2, 2, 6, 5]),
    // core-clk = clk_dma, cfgr-clk = clk_sys.
    ("rp1_dma", &[4, 2]),
    ("rp1_adc", &[7]),
    ("rp1_pwm0", &[8]),
    ("rp1_pwm1", &[9]),
    ("rp1_audio_out", &[10]),
    ("rp1_i2s0", &[11]),
    ("rp1_i2s1", &[11]),
    ("rp1_i2s2", &[11]),
    ("rp1_i2c0", &[2]),
    ("rp1_i2c1", &[2]),
    ("rp1_i2c2", &[2]),
    ("rp1_i2c3", &[2]),
    ("rp1_i2c4", &[2]),
    ("rp1_i2c5", &[2]),
    ("rp1_i2c6", &[2]),
    ("rp1_spi0", &[2]),
    ("rp1_spi1", &[2]),
    ("rp1_spi2", &[2]),
    ("rp1_spi3", &[2]),
    ("rp1_spi4", &[2]),
    ("rp1_spi5", &[2]),
    ("rp1_spi6", &[2]),
    ("rp1_spi7", &[2]),
    ("rp1_spi8", &[2]),
];
/// Consumers whose stock `assigned-clocks` name an RP1 clock (pwm, audio out): the SCMI ID.
/// Their `assigned-clock-parents` (audio out: `<&rp1_clocks 10>`, PLL_AUDIO) would still point
/// at the disabled clk-rp1 and defer the probe; an overlay cannot delete a property, so it is
/// replaced by one null phandle, which Linux skips (`of_clk_set_defaults`, clk-conf.c). SCMI
/// clocks have no parent Linux can select.
pub const BOARD_SCMI_ASSIGNED: &[(&str, u32)] =
    &[("rp1_pwm0", 8), ("rp1_pwm1", 9), ("rp1_audio_out", 10)];

pub fn dts(d: &Declaration, note: &[u8]) -> Result<String> {
    dts_with_layout(d, note, &d.shm_layout()?)
}

pub(crate) fn dts_with_layout(d: &Declaration, note: &[u8], shm: &ShmLayout<'_>) -> Result<String> {
    let abi = rp1_proto::note::Note::parse(note)?.version();
    let ddr_end = shm.area.size;
    let phys = shm.area.phys;
    let bytes = note
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    // BCM2712 DTBs use #address-cells = <2>, #size-cells = <1> at "/" and "/reserved-memory",
    // so every reg below is <addr_hi addr_lo size> (3 cells).
    let mut s = String::from("/dts-v1/;\n/plugin/;\n/ {\n");
    let mut n = 0;
    let mut fragment = |target: &str, content: &str| {
        s.push_str(&format!(
            "fragment@{n} {{ {target}; __overlay__ {{ {content} }}; }};\n"
        ));
        n += 1;
    };
    // The last overlay replaces the reservation with exactly the RP1-owned pins.
    // `check` still rejects shrinking any reservation in the supplied base DTB.
    let mut pins: Vec<_> = d
        .proc0
        .pins()
        .iter()
        .chain(&d.proc1.pins())
        .copied()
        .chain(d.startup_doorbell)
        .collect();
    if d.log.is_some() {
        pins.extend([14, 15]);
    }
    pins.sort();
    pins.dedup();
    let ranges = pins
        .chunk_by(|a, b| *b == *a + 1)
        .map(|range| format!("{} {}", range[0], range.len()))
        .collect::<Vec<_>>()
        .join(" ");
    fragment(
        "target = <&rp1_gpio>",
        &format!("gpio-reserved-ranges = <{ranges}>;"),
    );
    for i in d.owned_instances() {
        // The RP1 clock overlay already disables the stock PIO node.
        if i.kind == crate::board::Kind::Pio {
            debug_assert!(
                d.clock.authority == "rp1" && BOARD_NEEDS_STOCK_FIRMWARE.contains(&i.label)
            );
            continue;
        }
        fragment(
            &format!("target = <&{}>", i.label),
            "status = \"disabled\";",
        );
    }
    let dma_policy = if d.linux.dma_disable.is_empty() {
        String::new()
    } else {
        let paths = d
            .linux
            .dma_disable
            .iter()
            .map(|path| format!("{path:?}"))
            .collect::<Vec<_>>();
        format!(" rp1,allow-dma-disable = {};", paths.join(", "))
    };
    fragment(
        "target-path = \"/\"",
        &format!(
            r#"
        rp1-firmware {{ rp1,note = [{bytes}]; rp1,abi = <{abi}>; rp1,static-only;
            rp1,on-conflict = "{on_conflict}"; rp1,gpiomem = "{gpiomem}";{dma_policy} }};
        rp1_link: rp1-link@1f0040c000 {{ compatible = "generic-uio"; linux,uio-name = "rp1:{link}";
            reg = <0x1f 0x0040c000 0x4000>; status = "okay"; }};
        rp1-doorbell@1f000d0000 {{ compatible = "generic-uio"; linux,uio-name = "rp1:{doorbell}";
            reg = <0x1f 0x000d0000 0x4000>; status = "okay"; }};
        rp1-header@{phys:x} {{ compatible = "generic-uio"; linux,uio-name = "rp1:{header}";
            reg = <0 0x{phys:x} 0x{header_size:x}>; status = "okay"; }};
    "#,
            on_conflict = match d.linux.on_conflict {
                crate::board::OnConflict::Disable => "disable",
                crate::board::OnConflict::Refuse => "refuse",
            },
            gpiomem = match d.linux.gpiomem {
                crate::board::Gpiomem::Disable => "disable",
                crate::board::Gpiomem::Keep => "keep",
            },
            link = rp1_proto::uio::LINK,
            doorbell = rp1_proto::uio::DOORBELL,
            header = rp1_proto::uio::HEADER,
            header_size = rp1_proto::shm::HEADER_REGION_SIZE,
        ),
    );
    // RP1 -> Linux interrupt (`rp1_proto::irq`, only for `host_irq = true`): a child
    // of the rp1 node, so the rp1 driver populates it and its interrupt parent is rp1's MSI-X
    // domain. At the root, fw_devlink waits for the rp1 node as a supplier forever (HW
    // 2026-11-04: deferred). The UIO maps one 16 KiB page of PCIE_APBS (the 16K-page kernel's
    // minimum); nothing uses the mapping.
    if d.proc0.host_irq || d.proc1.host_irq {
        fragment(
            "target = <&rp1>",
            &format!(
                "rp1-irq@c040108000 {{ compatible = \"generic-uio\"; linux,uio-name = \"rp1:{}\";
            reg = <0xc0 0x40108000 0x0 0x4000>; interrupts = <{} 1>; status = \"okay\"; }};",
                rp1_proto::uio::IRQ,
                rp1_proto::irq::VECTOR
            ),
        );
    }
    // Independent of any other reservation (`final_conflicts` rejects overlaps).
    fragment(
        "target-path = \"/reserved-memory\"",
        &format!("rp1-shm@{phys:x} {{ no-map; reg = <0 0x{phys:x} 0x{ddr_end:x}>; }};"),
    );
    for r in &shm.regions {
        let addr = phys + u64::from(r.ddr_offset);
        fragment(
            "target-path = \"/\"",
            &format!(
                "rp1-{}@{addr:x} {{ compatible = \"generic-uio\"; linux,uio-name = \"rp1:{}\"; reg = <0 0x{addr:x} 0x{:x}>; status = \"okay\"; }};",
                r.spec.name, r.spec.name, r.ddr_len
            ),
        );
    }
    // rp1-mailbox keeps HOST_EVENTS (hwirq 58) and stays SCMI's transport; UIO cannot share that
    // IRQ (HW 2026-10-28: -EBUSY). RP1 -> Linux interrupts use MSI-X vector 29 instead
    // (`rp1_proto::irq`, opt-in `rp1:irq` above); otherwise Linux polls the link page.
    // The PoC OpenAMP remoteproc (mailbox channels 1..3) has no label; the stock DTB has no
    // such node, so this leaves an empty disabled
    // `/openamp-address-space` there (inert: no compatible) and disables it in a PoC DT.
    fragment(
        "target-path = \"/\"",
        "openamp-address-space { status = \"disabled\"; };",
    );
    if d.clock.authority == "rp1" {
        // design §6/§9: RP1 owns its clocks. Linux's clk-rp1 is disabled (otherwise
        // clk_disable_unused stops clocks of RP1-only blocks) and the stock DT gets the SCMI
        // transport rp1_hal::scmi serves: mailbox channel 0 + shmem in shared SRAM.
        let shmem = rp1_proto::LINK_START as usize - 0x2000_0000 + crate::metadata::SCMI_OFFSET;
        fragment("target = <&rp1_clocks>", "status = \"disabled\";");
        // The stock RP1 firmware client uses the same mailbox channel 0 (and the shmem@ff00
        // page); rp1-hal does not implement that protocol.
        fragment("target = <&rp1_firmware>", "status = \"disabled\";");
        fragment("target = <&rp1_fw_shmem>", "status = \"disabled\";");
        fragment(
            "target = <&sram>",
            &format!(
                "rp1_scmi_shmem: scmi@{shmem:x} {{ compatible = \"arm,scmi-shmem\"; reg = <0x{shmem:x} 0x100>; }};"
            ),
        );
        // /firmware is populated by Linux (of_platform_default_populate_init).
        fragment(
            "target-path = \"/\"",
            r#"
        firmware {
            rp1_scmi: scmi { compatible = "arm,scmi"; mboxes = <&rp1_mbox 0>; shmem = <&rp1_scmi_shmem>;
                #address-cells = <1>; #size-cells = <0>;
                rp1_scmi_clocks: protocol@14 { reg = <0x14>; #clock-cells = <1>; };
            };
        };
    "#,
        );
        // Clock consumers: the SCMI table (rp1_hal::scmi) serves uart_apb (0) and uart (1),
        // so every RP1 UART is switched (Linux may enable any of them, e.g. dtoverlay=uart1-pi5).
        for uart in 0..=5 {
            fragment(
                &format!("target = <&rp1_uart{uart}>"),
                "clocks = <&rp1_scmi_clocks 1>, <&rp1_scmi_clocks 0>; clock-names = \"uartclk\", \"apb_pclk\";",
            );
        }
        // Every other RP1 clock consumer (rp1_hal::scmi serves the clocks of the blocks Linux
        // owns; rp1_hal::linux_blocks releases their resets). A consumer the image declares is
        // already disabled above; retargeting it too is harmless.
        for (label, ids) in BOARD_SCMI_CONSUMERS {
            let cells = ids
                .iter()
                .map(|i| format!("<&rp1_scmi_clocks {i}>"))
                .collect::<Vec<_>>()
                .join(", ");
            fragment(
                &format!("target = <&{label}>"),
                &format!("clocks = {cells};"),
            );
        }
        for (label, id) in BOARD_SCMI_ASSIGNED {
            fragment(
                &format!("target = <&{label}>"),
                &format!(
                    "assigned-clocks = <&rp1_scmi_clocks {id}>; assigned-clock-parents = <0>;"
                ),
            )
        }
        for label in BOARD_NEEDS_STOCK_FIRMWARE {
            fragment(&format!("target = <&{label}>"), "status = \"disabled\";");
        }
        // PoC lab DT (PCIe handoff study, HW 2026-10-08): hold PERST 20 ms with the refclk
        // running so the RP1 endpoint bring-up after PERSTn (rp1_hal::cold) is reliable.
        fragment("target = <&pcie2>", "brcm,tperst-clk-ms = <20>;");
    }
    s.push_str("};\n");
    Ok(s)
}

/// Final-DTB ownership check (declaration-and-note.md §3.2 step 3, design §9): every conflict
/// between the note's OWNERSHIP/SHM records and what Linux would see in `dtb`.
/// The same code runs in the loader (`rp1_dt::check`).
pub fn final_conflicts(dtb: &[u8], note: &[u8]) -> Result<Vec<String>> {
    Ok(rp1_dt::check::final_conflicts(
        &rp1_dt::fdt::Fdt::parse(dtb)?,
        note,
    )?)
}

/// What rp1boot will do at boot with this overlay on `base` (sharing design §2.1): the same
/// code as the loader ([`rp1_dt::check::enforce`]) run on the host.
#[derive(Debug)]
pub struct BootPrediction {
    pub policy: rp1_dt::check::Policy,
    pub plan: rp1_dt::check::Plan,
}

/// Apply `dtbo` to `base` with the loader's overlay code and predict the boot-time
/// enforcement. `Err` means the loader would also stop (malformed input or a failed recheck).
///
/// `base` must be what the firmware hands over (its DTB with the config.txt overlays), not a DTB
/// taken after rp1boot (e.g. `/sys/firmware/fdt`): that one already has `/rp1-firmware` and the
/// disabled nodes, so the prediction would be wrong. It is rejected.
pub fn predict_boot(base: &[u8], dtbo: &[u8], note: &[u8]) -> Result<BootPrediction> {
    let before = rp1_dt::fdt::Fdt::parse(base)?;
    if before.find("/rp1-firmware").is_some() {
        return Err(
            "the base DTB already has /rp1-firmware: it was taken after rp1boot \
             (e.g. /sys/firmware/fdt). Use the firmware DTB with the config.txt overlays \
             applied (fdtoverlay -i <board>.dtb -o merged.dtb <overlay>.dtbo ...)"
                .into(),
        );
    }
    let mut after = before.clone();
    rp1_dt::overlay::apply(&mut after, dtbo).map_err(|e| format!("applying the overlay: {e}"))?;
    let (policy, plan) = rp1_dt::check::enforce(&before, &mut after, note)?;
    Ok(BootPrediction { policy, plan })
}

impl BootPrediction {
    /// Human-readable lines: one per node rp1boot would disable, or per refusal reason.
    pub fn report(&self) -> Vec<String> {
        use rp1_dt::check::Plan;
        match &self.plan {
            Plan::Disable(nodes) => nodes
                .iter()
                .map(|d| {
                    format!(
                        "rp1boot would disable {}{}{}: {}",
                        d.path,
                        d.label
                            .as_deref()
                            .map_or(String::new(), |l| format!(" (&{l})")),
                        if d.policy_only {
                            " [gpiomem policy, expected]"
                        } else {
                            ""
                        },
                        d.reasons.join("; ")
                    )
                })
                .collect(),
            Plan::Refuse(reasons) => reasons
                .iter()
                .map(|r| format!("rp1boot would refuse: {r}"))
                .collect(),
        }
    }

    /// Nodes disabled because of an ownership conflict (not only the gpiomem policy).
    pub fn conflict_disables(&self) -> usize {
        match &self.plan {
            rp1_dt::check::Plan::Disable(nodes) => nodes.iter().filter(|d| !d.policy_only).count(),
            rp1_dt::check::Plan::Refuse(_) => 0,
        }
    }

    /// `Err` when the build or `cargo rp1 check --dtb` must fail: a refusal always, conflict
    /// disables unless `allow_boot_disable`. The gpiomem policy alone never fails.
    pub fn verdict(&self, allow_boot_disable: bool) -> std::result::Result<(), String> {
        let lines = self.report().join("\n  ");
        if matches!(self.plan, rp1_dt::check::Plan::Refuse(_)) {
            return Err(format!(
                "rp1boot would refuse to start RP1 with this DTB:\n  {lines}"
            ));
        }
        let n = self.conflict_disables();
        if n > 0 && !allow_boot_disable {
            return Err(format!(
                "rp1boot would disable {n} Linux node(s) that conflict with RP1 ownership:\n  \
                 {lines}\nfix the declaration or the config.txt overlays"
            ));
        }
        Ok(())
    }
}

/// E6 (`RP1_BOARD_DTB`): fail when rp1boot would refuse or disable a conflicting Linux node.
pub fn board_dtb_check(base: &Path, dtbo: &[u8], note: &[u8]) -> Result<BootPrediction> {
    let bytes =
        std::fs::read(base).map_err(|e| format!("RP1_BOARD_DTB {}: {e}", base.display()))?;
    let prediction = predict_boot(&bytes, dtbo, note)
        .map_err(|e| format!("RP1_BOARD_DTB {}: {e}", base.display()))?;
    prediction.verdict(false).map_err(|e| {
        format!(
            "RP1_BOARD_DTB {}: {e} (or build without RP1_BOARD_DTB and accept them at boot)",
            base.display()
        )
    })?;
    Ok(prediction)
}
