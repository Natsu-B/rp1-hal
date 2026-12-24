use super::*;
use crate::{
    metadata::{Declaration, TypeInfo},
    resources, wire,
};
use std::{fs, path::Path};

fn fixture() -> Declaration {
    let mut d: Declaration = toml::from_str(
        r#"
startup_doorbell = 26
[proc0]
wait_timer = "ALARM1"
[proc1]
host_irq = true
doorbell = 27

[[shm]]
name = "type"
kind = "ring"
core = "proc1"
direction = "rp1-to-linux"
notify = "irq"
overflow = "overwrite"
message = "Word"
depth = 32

[[shm]]
name = "down"
kind = "ring"
core = "proc1"
direction = "linux-to-rp1"
notify = "irq"
message = "crate::types::Word"
depth = 256

[[shm]]
name = "trace"
kind = "block"
core = "proc0"
type = "core::primitive::u32"
writer = "linux"
"#,
    )
    .unwrap();
    d.types.extend([
        ("Word".into(), TypeInfo::of::<[u32; 4]>()),
        ("crate::types::Word".into(), TypeInfo::of::<[u32; 4]>()),
        ("core::primitive::u32".into(), TypeInfo::of::<u32>()),
    ]);
    d.validate().unwrap();
    d
}

#[test]
fn startup_handler_acks_a_plain_doorbell_without_a_receiving_ring() {
    for core in 0..2 {
        for custom in [false, true] {
            let mut d: Declaration = toml::from_str(
                "startup_doorbell=26\n[proc0]\nwait_timer='ALARM1'\n[proc1]\nhost_irq=true",
            )
            .unwrap();
            let c = if core == 0 {
                &mut d.proc0
            } else {
                &mut d.proc1
            };
            c.doorbell = Some(27);
            c.custom_doorbell_handler = custom;
            d.validate().unwrap();
            let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
            let handler = source
                .split_once(&format!("fn doorbell_proc{core}() {{\n"))
                .unwrap()
                .1
                .split_once("\n}\n")
                .unwrap()
                .0;
            let ack = format!("Doorbell{core}::new() }}.ack_and_signal();");
            assert_eq!(handler.matches(&ack).count(), usize::from(!custom));
            assert_eq!(handler.contains("IO_BANK0_user"), custom);
        }
    }
}

#[test]
fn generated_resources_only_reference_their_link_features() {
    let plain = toml::from_str::<Declaration>("").unwrap();
    let source = resources(&plain, &[], &plain.shm_layout().unwrap()).unwrap();
    assert!(!source.contains("rp1_link"));
    assert!(!source.contains("pub mod link"));

    let mut d = fixture();
    let full = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    assert!(full.contains("pub link: link::Proc0LinkInit"));
    assert!(full.contains("pub link: link::Proc1LinkInit"));
    assert!(full.contains("fn doorbell_proc1()"));
    assert!(full.contains(
        "pub type IO_BANK0 = ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::Bank0Irq, 0, 1, ::rp1_rt::interrupt::FixedDoorbell>;"
    ));
    assert!(full.contains("pub fn open(self, irq: &mut super::proc1_irq::IO_BANK0)"));
    assert!(full.contains("fn doorbell_proc0()"));
    assert!(full.contains(r#"export_name = "__rp1_p1_IO_BANK0""#));
    assert_eq!(
        full.matches("impl sealed::Admitted for IO_BANK0").count(),
        0
    );
    d.proc1.gpio = vec![22];
    d.proc1.gpio_irq = vec![22];
    d.validate().unwrap();
    let shared = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    assert!(shared.contains("gpio::__irq_pending::<1>(0x400000)"));
    assert!(shared.contains("__rp1_p1_IO_BANK0_user()"));
    assert!(shared.contains("Bank0Irq, 0, 1, ::rp1_rt::interrupt::SharedDoorbell>"));
    let layout = crate::custom_irq_assertions(&d).unwrap();
    assert!(layout.contains("ASSERT(__rp1_p1_IO_BANK0_user != __rp1_default_irq"));
    d.proc1.custom_doorbell_handler = true;
    let custom = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    assert!(custom.contains("fn doorbell_proc1()"));
    assert!(custom.contains(
        "pub type IO_BANK0 = ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::Bank0Irq, 0, 1, ::rp1_rt::interrupt::SharedDoorbell>;"
    ));
    assert_eq!(
        custom.matches("impl sealed::Admitted for IO_BANK0").count(),
        1
    );
    assert!(d.validate().is_ok());
    d.proc1.custom_doorbell_handler = false;
    d.proc1.gpio_irq.clear();
    d.proc1.gpio.clear();

    d.shm.remove(2);
    let source = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    assert!(!source.contains("Proc0Link"));
    assert!(source.contains("pub link: link::Proc1LinkInit"));
    assert!(source.contains("pub host_irq: ::rp1_link::notify::VectorOwner"));

    d.shm.clear();
    d.startup_doorbell = None;
    d.proc1.host_irq = false;
    let irq_only = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    assert!(!irq_only.contains("pub mod link"));
    // A doorbell exists without shm too: pre-Ready users answer it.
    assert!(irq_only.contains("pub type Doorbell1 = ::rp1_link::notify::Doorbell<27, 1>;"));
    assert!(irq_only.contains("pub doorbell: Doorbell1,"));
    assert!(irq_only.contains("doorbell: unsafe { Doorbell1::new() },"));
    assert!(!irq_only.contains("Doorbell0"));

    d.proc1.doorbell = None;
    d.proc0.host_irq = false;
    let no_notifier = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    assert!(!no_notifier.contains("rp1_link"));
}

#[test]
fn generated_doorbell_handler_links() {
    let mut d = fixture();
    d.startup_doorbell = Some(26);
    // The downlink reader is the MSI-X publisher for credit.
    d.shm[1].overflow = Some(crate::metadata::Overflow::Overwrite);
    d.proc0.wait_timer = crate::metadata::Alarm::from_name("ALARM1");
    d.validate().unwrap();
    let shm = d.shm_layout().unwrap();
    let note = wire::descriptor_with_layout("wake", "0.1.0", &d, [0; 32], [0; 20], &shm).unwrap();
    let generated = resources(&d, &note, &shm).unwrap().replace(
        r#"include_bytes!(concat!(env!("OUT_DIR"),"/rp1-app.dtbo"))"#,
        r#"b"""#,
    );
    // The normal fixture uses custom handlers. This declaration must take the generated path.
    // rp1-link's doorbell_reads_its_bank_after_clear checks the callee with fake MMIO.
    assert!(generated.contains("Doorbell1::new() }.ack_and_signal()"));
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        "{generated}
static_assertions::assert_impl_all!(rp1_link::notify::VectorOwner: Send);
static_assertions::assert_not_impl_any!(rp1_link::notify::VectorOwner: Sync);
unsafe extern \"C\" {{ fn __rp1_p1_IO_BANK0(); }}
fn main() {{
    std::hint::black_box(__rp1_p1_IO_BANK0 as unsafe extern \"C\" fn());
}}"
    );
    trybuild::TestCases::new().pass(write_case(dir.path(), "pass", source));
}

#[test]
fn generated_bank0_dispatcher_handles_coincident_and_late_gpio() {
    let mut d = fixture();
    for (core, pin) in [(&mut d.proc0, 21), (&mut d.proc1, 22)] {
        core.gpio = vec![pin];
        core.gpio_irq = vec![pin];
    }
    d.startup_doorbell = Some(26);
    d.shm[1].overflow = Some(crate::metadata::Overflow::Overwrite);
    d.proc0.wait_timer = crate::metadata::Alarm::from_name("ALARM1");
    d.validate().unwrap();
    let generated = resources(&d, &[], &d.shm_layout().unwrap()).unwrap();
    for core in 0..2 {
        assert!(generated.contains(&format!(
            "Bank0Irq, 0, {core}, ::rp1_rt::interrupt::SharedDoorbell>"
        )));
    }
    assert!(generated.contains("startup_doorbell: &mut super::proc0_irq::IO_BANK0"));
    assert!(generated.contains("fn enable_on_request(pcie: &mut Pcie"));
    assert!(generated.contains("generated::enable_on_request(pcie, startup_doorbell, timeout"));
    assert!(generated.contains("pub fn open(self, irq: &mut super::proc1_irq::IO_BANK0)"));
    assert!(generated.contains("generated::open(self, Self::try_open)"));
    assert!(generated.contains("open_until(self, irq: &mut super::proc1_irq::IO_BANK0"));

    let (_, function) = generated.split_once("fn doorbell_proc1() {").unwrap();
    let (body, _) = function.split_once("\n}\n").unwrap();
    let body = body
        .replace("Doorbell1::new() }.ack_and_signal()", "ack_data() }")
        .replace(
            "::rp1_link::notify::__startup_owner_irq::<26>()",
            "startup_kick()",
        )
        .replace("::rp1_hal::gpio::__irq_pending", "gpio_pending");
    // Proc1 owns the vector, so its dispatcher also services the startup kick first.
    assert!(body.contains("unsafe { startup_kick() };"));
    let source = format!(
        r#"
use std::sync::atomic::{{AtomicBool, AtomicU8, Ordering::Relaxed}};
static DATA: AtomicBool = AtomicBool::new(true);
static GPIO: AtomicBool = AtomicBool::new(true);
static CALLS: AtomicU8 = AtomicU8::new(0);
static KICKS: AtomicU8 = AtomicU8::new(0);

unsafe fn startup_kick() {{ KICKS.fetch_add(1, Relaxed); }}
unsafe fn ack_data() {{ DATA.store(false, Relaxed); }}
unsafe fn gpio_pending<const CORE: u8>(mask: u32) -> bool {{
    assert_eq!((CORE, mask), (1, 1 << 22));
    GPIO.load(Relaxed)
}}

#[unsafe(no_mangle)]
unsafe extern "C" fn __rp1_p1_IO_BANK0_user() {{
    assert!(!DATA.load(Relaxed));
    assert!(GPIO.swap(false, Relaxed));
    if CALLS.fetch_add(1, Relaxed) == 0 {{
        GPIO.store(true, Relaxed);
    }}
}}

fn dispatch() {{ {body} }}

fn main() {{
    dispatch();
    assert_eq!(CALLS.load(Relaxed), 1);
    // The simulated level line re-pends on return after an edge in the user hook.
    assert!(GPIO.load(Relaxed));
    dispatch();
    assert_eq!(CALLS.load(Relaxed), 2);
    assert!(!GPIO.load(Relaxed));
    DATA.store(true, Relaxed);
    dispatch();
    assert!(!DATA.load(Relaxed));
    assert_eq!(CALLS.load(Relaxed), 2);
    assert_eq!(KICKS.load(Relaxed), 3);
}}
"#
    );
    let dir = tempfile::tempdir().unwrap();
    trybuild::TestCases::new().pass(write_case(dir.path(), "pass", source));
}

#[test]
fn every_region_has_an_alias_that_names_its_notifier() {
    let d = fixture();
    let (body, _) = fragment(&d);
    for alias in [
        "pub type Type = transport::RingTx<crate::Word, transport::notify::HostIrq>;",
        "pub type Down = transport::RingRx<crate::types::Word, super::WakeDoorbell1>;",
        "pub type Trace = transport::Block<::core::primitive::u32>;",
        "pub r#type: Type,",
        "pub down: Down,",
        "r#type: unsafe { generated::irq_ring_tx(REGIONS[0], false) }?,",
        "down: unsafe { generated::irq_ring_rx(REGIONS[1], false, false) }?,",
    ] {
        assert!(body.contains(alias), "{alias}\n{body}");
    }
    let mut poll = d.clone();
    for r in &mut poll.shm {
        if r.kind == crate::metadata::EndpointKind::Ring {
            r.notify = Some(crate::metadata::Directional::Shared(
                crate::metadata::Notify::Poll,
            ));
        }
    }
    let (body, _) = fragment(&poll);
    assert!(
        body.contains("pub type Type = transport::RingTx<crate::Word>;"),
        "{body}"
    );
    assert!(
        body.contains("pub type Down = transport::RingRx<crate::types::Word>;"),
        "{body}"
    );
}

#[test]
fn aliases_must_be_distinct_and_free() {
    let mut d = fixture();
    d.shm[1].name = "ty_pe".into();
    d.shm[0].name = "ty__pe".into();
    let error = generate(&d, &d.shm_layout().unwrap(), &[], None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "SHM names \"ty__pe\" and \"ty_pe\" both give the type alias TyPe; rename one"
    );
    let mut d = fixture();
    d.shm[1].name = "proc1_link".into();
    let error = generate(&d, &d.shm_layout().unwrap(), &[], None).unwrap_err();
    assert!(
        error.to_string().contains("type alias Proc1Link"),
        "{error}"
    );
}

#[test]
fn unrepresentable_field_names_point_to_the_declaration() {
    let mut d = fixture();
    d.shm[0].name = "self".into();
    let error = generate(&d, &d.shm_layout().unwrap(), &[], None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "SHM name \"self\" cannot be a Rust field; rename this region"
    );
}

#[test]
fn reserved_field_names_become_raw_identifiers() {
    for name in [
        "abstract", "become", "box", "final", "macro", "priv", "try", "yield",
    ] {
        assert_eq!(field_name(name).unwrap(), format!("r#{name}"));
    }
    assert_eq!(field_name("control").unwrap(), "control");
}

fn fragment(d: &Declaration) -> (String, Vec<u8>) {
    let shm = d.shm_layout().unwrap();
    let note =
        wire::descriptor_with_layout("fixture", "0.1.0", d, [0x45; 32], [0x67; 20], &shm).unwrap();
    (generate(d, &shm, &note, d.wake_config(&shm)).unwrap(), note)
}

fn write_case(dir: &Path, name: &str, source: String) -> std::path::PathBuf {
    let path = dir.join(format!("{name}.rs"));
    fs::write(
        &path,
        format!(
            "type Word = [u32; 4];\nmod types {{ pub type Word = super::Word; }}\n\
             type WakeDoorbell1 = ::rp1_link::notify::WakeDoorbell<27, 1>; \
             #[allow(dead_code, non_camel_case_types)] mod proc0_irq {{ pub type IO_BANK0 = \
             ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::Bank0Irq, 0, 0, \
             ::rp1_rt::interrupt::FixedDoorbell>; }}\n\
             #[allow(dead_code, non_camel_case_types)] mod proc1_irq {{ pub type IO_BANK0 = \
             ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::Bank0Irq, 0, 1, \
             ::rp1_rt::interrupt::FixedDoorbell>; }}\n{source}"
        ),
    )
    .unwrap();
    let snapshot = Path::new("tests/ui-link").join(format!("{name}.stderr"));
    if name != "pass" {
        let expected = fs::read_to_string(snapshot).unwrap();
        fs::write(
            path.with_extension("stderr"),
            expected.replace("$CASE", path.to_str().unwrap()),
        )
        .unwrap();
    }
    path
}

#[test]
fn generated_types_and_layout() {
    let d = fixture();
    let (body, note) = fragment(&d);
    let dir = tempfile::tempdir().unwrap();
    let t = trybuild::TestCases::new();
    let pass = include_str!("../../tests/ui-link/pass.inc");
    t.pass(write_case(
        dir.path(),
        "pass",
        format!("mod link {{\n{body}\nconst NOTE: &[u8] = &{note:?};\n{pass}"),
    ));

    let mut wrong_size = d.clone();
    wrong_size.types.get_mut("Word").unwrap().size = 24;
    let mut wrong_id = d.clone();
    wrong_id.types.get_mut("Word").unwrap().id ^= 1;
    for (name, declaration) in [("wrong_size", wrong_size), ("wrong_id", wrong_id)] {
        let (body, _) = fragment(&declaration);
        t.compile_fail(write_case(
            dir.path(),
            name,
            format!("mod link {{\n{body}}}\nfn main() {{}}"),
        ));
    }

    t.compile_fail(write_case(
        dir.path(),
        "open_twice",
        format!(
            "mod link {{\n{body}}}\n\
         fn reopen(init: link::Proc1LinkInit) {{\n\
             let _ = init.try_open();\n\
             let _ = init.try_open();\n\
         }}\n\
         fn main() {{}}",
        ),
    ));
}

const PING: &str = r#"
[[shm]]
name = "ping"
kind = "rpc"
core = "proc1"
message = "Word"
reply = "Pong"
depth = 1
notify = { dn = "irq", up = "poll" }
"#;

fn named(body: &str) -> Declaration {
    let mut d: Declaration = toml::from_str(&format!(
        "startup_doorbell = 26\n[proc0]\nwait_timer = 'ALARM1'\n[proc1]\nhost_irq = true\ndoorbell = 27\n{body}"
    ))
    .unwrap();
    d.types.extend([
        ("Word".into(), TypeInfo::of::<[u32; 4]>()),
        ("Pong".into(), TypeInfo::of::<u32>()),
    ]);
    d
}

#[test]
fn named_endpoints_share_one_layout() {
    use rp1_proto::note::{Note, RPC, SHM_REGION, rpc_name};

    let events = PING
        .replace("ping", "events")
        .replace("rpc", "channel")
        .replace("depth = 1", "depth = { dn = 2, up = 4 }");
    let status = PING
        .replace("ping", "status")
        .replace("depth = 1", "depth = 8");
    let d = named(&format!("{PING}{events}{status}"));
    d.validate().unwrap();
    let (body, desc) = fragment(&d);
    let note = Note::parse(&desc).unwrap();
    let names: Vec<_> = note
        .records()
        .map(std::result::Result::unwrap)
        .filter(|record| record.kind == RPC)
        .map(|record| {
            assert_eq!(record.flags, 0);
            rpc_name(record.value).unwrap()
        })
        .collect();
    assert_eq!(names, ["ping", "status"]);
    let regions: Vec<_> = note
        .records()
        .map(std::result::Result::unwrap)
        .filter(|r| r.kind == SHM_REGION)
        .map(|r| ShmRegion::parse(r.value).unwrap())
        .collect();
    let expected = [
        ("ping-dn", ShmKind::RingToRp1, 1),
        ("ping-up", ShmKind::RingToLinux, 1),
        ("events-dn", ShmKind::RingToRp1, 2),
        ("events-up", ShmKind::RingToLinux, 4),
        ("status-dn", ShmKind::RingToRp1, 8),
        ("status-up", ShmKind::RingToLinux, 8),
    ];
    assert_eq!(
        regions
            .iter()
            .map(|r| (r.name, r.kind, r.depth))
            .collect::<Vec<_>>(),
        expected
    );
    let out = tempfile::tempdir().unwrap();
    let dts = out.path().join("named.dts");
    let dtbo = out.path().join("named.dtbo");
    fs::write(&dts, crate::overlay::dts(&d, &desc).unwrap()).unwrap();
    crate::overlay::compile(&dts, &dtbo).unwrap();
    let overlay = fs::read(dtbo).unwrap();
    let has = |name: &str| {
        let name = format!("rp1:{name}\0");
        overlay
            .windows(name.len())
            .any(|bytes| bytes == name.as_bytes())
    };
    assert!(has("shm"));
    for (r, index) in regions.iter().zip(0..) {
        assert_eq!(r.notify_irq, index % 2 == 0);
        assert!(!r.overwrite);
        assert!(!has(r.name), "{} has a node of its own", r.name);
    }

    let t = trybuild::TestCases::new();
    t.pass(write_case(out.path(), "pass", format!(
        "type Pong = u32;\nmod link {{\n{body}}}\n\
         fn main() {{\n\
             let _: fn(link::Proc1Link) -> rp1_link::Server<Word, Pong, rp1_link::notify::Poll, WakeDoorbell1> = |l| l.ping;\n\
             let _: fn(link::Proc1Link) -> rp1_link::Channel<Pong, Word, rp1_link::notify::Poll, WakeDoorbell1> = |l| l.events;\n\
         }}"
    )));
}

/// Lab images keep the LAB window; other images may use the page up to its end.
#[test]
fn sram_regions_end_below_the_lab_window_only_in_lab_images() {
    let mut d = named(
        "[[shm]]\nname='down'\nkind='ring'\ncore='proc1'\ndirection='linux-to-rp1'\nmessage='Big'\ndepth=2\n",
    );
    // From 0x18c0: 128 B of indices and two slots of 8 B plus the message.
    for (ty, end, lab, product) in [
        (TypeInfo::of::<[u8; 4792]>(), 0x3ec0, true, true),
        (TypeInfo::of::<[u8; 4824]>(), 0x3f00, false, true),
        (TypeInfo::of::<[u8; 4832]>(), 0x3f10, false, false),
    ] {
        d.types.insert("Big".into(), ty);
        for (is_lab, fits) in [(true, lab), (false, product)] {
            d.lab = is_lab;
            match d.shm_layout() {
                Ok(layout) => {
                    assert!(fits, "{end:#x} lab={is_lab}");
                    assert_eq!(layout.area.sram_end, end);
                }
                Err(e) => {
                    assert!(!fits, "{end:#x} lab={is_lab}: {e}");
                    assert!(e.to_string().contains("link page SRAM budget exceeded"));
                }
            }
        }
    }
}

#[test]
fn named_endpoint_limits() {
    for bad in [
        PING.replace("depth = 1", "depth = { dn = 1, up = 1 }"),
        PING.replace("ping", "abcdefghijklmnopqrstuv"),
        PING.replace("ping", "header"),
        format!("{PING}{PING}"),
    ]
    .into_iter()
    .chain(
        // Each with a value it may take on a ring or block.
        [
            ("direction", "linux-to-rp1"),
            ("overflow", "reject"),
            // An overwrite reply ring, which `Server` refuses at run time.
            ("overflow", "overwrite"),
            ("writer", "rp1"),
            ("type", "Word"),
            ("placement", "reader-local"),
        ]
        .map(|(key, value)| format!("{PING}{key} = \"{value}\"\n")),
    ) {
        assert!(named(&bad).validate().is_err(), "{bad}");
    }
    named(&PING.replace("ping", "abcdefghijklmnopqrstu"))
        .validate()
        .unwrap();

    let d = named(&format!(
        "{}{}",
        PING.replace("ping", "pi_ng"),
        PING.replace("ping", "pi__ng")
    ));
    assert!(
        generate(&d, &d.shm_layout().unwrap(), &[], None)
            .unwrap_err()
            .to_string()
            .contains("PiNg")
    );

    let mut d = named(
        &(0..16)
            .map(|i| PING.replace("ping", &format!("ping{i}")))
            .collect::<String>(),
    );
    d.validate().unwrap();
    let (_, desc) = fragment(&d);
    assert!(rp1_proto::note::Note::parse(&desc).is_ok());
    d.shm.push(
        named(
            &PING
                .replace("ping", "more")
                .replace("rpc", "ring")
                .replace("reply = \"Pong\"", "direction = \"linux-to-rp1\"")
                .replace(
                    "notify = { dn = \"irq\", up = \"poll\" }",
                    "notify = \"irq\"",
                ),
        )
        .shm
        .remove(0),
    );
    assert!(d.validate().unwrap_err().to_string().contains("at most 32"));
}

#[test]
fn generated_ownership_is_checked_by_rust() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = fixture();
    assert!(
        !resources(&d, &[], &d.shm_layout().unwrap())
            .unwrap()
            .contains("PioParts")
    );
    d.proc0.gpio = vec![22];
    d.proc0.gpio_irq = vec![22];
    d.proc1.gpio = vec![13];
    d.proc1.timer = vec![crate::metadata::Alarm::from_name("ALARM0").unwrap()];
    d.proc1.systick = true;
    d.proc1.instances.insert(
        "pio".into(),
        crate::metadata::Instance::Pio(crate::metadata::PioSelection {
            sms: vec![0, 3],
            pins: vec![12],
        }),
    );
    d.proc1.instances.insert(
        "dma".into(),
        crate::metadata::Instance::Dma(crate::metadata::DmaChannels {
            channels: Some(vec![0, 2]),
            ..Default::default()
        }),
    );
    d.validate().unwrap();
    let mut split = d.clone();
    let pio = split.proc1.instances.remove("pio").unwrap();
    split.proc0.instances.insert("pio".into(), pio);
    split.validate().unwrap();
    assert!(
        !resources(&split, &[], &split.shm_layout().unwrap())
            .unwrap()
            .contains("::rp1_hal::dma::PioRequests")
    );
    let generated = resources(&d, &[], &d.shm_layout().unwrap())
        .unwrap()
        .replace(
            r#"include_bytes!(concat!(env!("OUT_DIR"),"/rp1-app.dtbo"))"#,
            r#"b"""#,
        );
    fs::write(dir.path().join("resources.inc"), generated).unwrap();
    let harness = r#"
type Word = [u32; 4];
mod types { pub type Word = super::Word; }
include!("resources.inc");
"#;
    let t = trybuild::TestCases::new();
    let pass = dir.path().join("ownership_pass.rs");
    fs::write(
        &pass,
        format!(
            "{harness}
#[rp1_rt::interrupt(proc1)]
fn TIMER_0() {{}}
fn channels(dma: rp1::Proc1DmaChannels) {{
    let _: rp1::DmaChannel<0> = dma.ch0;
    let _: rp1::DmaChannel<2> = dma.ch2;
}}
fn pio_dma<'a>(
    dma: &'a mut rp1::Proc1DmaChannels,
    tx: &'a mut rp1_hal::dma::PioTx<'_, '_, 0>,
    source: &'a mut rp1_hal::dma::Lease<'_>,
) -> Result<rp1_hal::dma::PioTxTransfer<'a, rp1::DmaMode>, rp1_hal::dma::Error> {{
    dma.ch0.try_start_to_pio(source, tx)
}}
fn free_subset(dma: rp1::Proc1DmaChannels) -> Result<rp1::Proc1Dma,
    rp1_hal::FreeError<rp1::Proc1DmaChannels, rp1_hal::dma::Error>> {{
    dma.try_free()
}}
fn gpio(p: rp1::Proc0Resources) -> rp1_hal::gpio::Pin<22> {{ p.pins.gpio22 }}
const _: () = assert!(rp1::PioParts::SM_MASK == 9);
fn pio_sms(parts: rp1::PioParts, clocks: &rp1_hal::clocks::Clocks) {{
    use rp1_hal::pio::PIOExt;
    let (_, sms) = parts.split(clocks).unwrap();
    let _: rp1_hal::pio::UninitStateMachine<0> = sms.sm0;
    let _: rp1_hal::pio::UninitStateMachine<3> = sms.sm3;
}}
fn pio(p: rp1::Proc1Resources) -> (rp1::PioParts, rp1_hal::pio::PioPin<12>) {{ (p.pio, p.pins.gpio12) }}
#[rp1_rt::interrupt(proc0)]
fn IO_BANK0() {{}}
fn alarm(irq: rp1::proc1_irq::TIMER_0) -> rp1_rt::interrupt::Binding<rp1_rt::interrupt::AlarmIrq<0>, 26, 1> {{ irq }}
fn systick(p: rp1::Proc1Resources) -> rp1_hal::systick::SysTick<1> {{ p.systick }}
#[rp1_rt::interrupt(proc1)]
fn SysTick() {{}}
{}",
            include_str!("../../tests/ui-link/ownership_core_local.inc"),
        ),
    )
    .unwrap();
    t.pass(pass);
    for (name, body) in [
        (
            "ownership_pio",
            r#"fn wrong_core(p: rp1::Proc0Resources) {
    let _ = p.pio;
}
fn take(_: rp1::PioParts) {}
fn twice(p: rp1::Proc1Resources) {
    take(p.pio);
    take(p.pio);
}
fn missing_pin(p: rp1::Proc1Resources) {
    let _ = p.pins.gpio22;
}
fn ordinary_gpio_is_not_pio(p: rp1::Proc1Resources) {
    let _ = rp1_hal::pio::Pins::new().input(p.pins.gpio13, rp1_hal::gpio::PadConfig::INPUT_DEFAULT);
}
fn missing_sm(p: rp1::PioStateMachines) {
    let _ = p.sm1;
}
fn send<T: Send>() {}
fn pass_between_cores() {
    send::<rp1::PioParts>();
}
fn main() {}
"#,
        ),
        (
            "ownership_admission",
            r#"fn use_pin(_: rp1_hal::gpio::Pin<22>) {}
fn duplicate_pin(p: rp1::Proc0Resources) {
    use_pin(p.pins.gpio22);
    use_pin(p.pins.gpio22);
}
fn wrong_route(p: rp1::Proc0Resources) {
    let _ = rp1_hal::uart::Pins::<1>::builder().tx(p.pins.gpio22);
}
fn host_alarm(p: rp1::Proc0Resources) {
    let _ = p.TIMER_ALARM3;
}
fn unlisted_channel(dma: rp1::Proc1DmaChannels) {
    let _ = dma.ch1;
}
fn main() {}
"#,
        ),
        (
            "ownership_dma_release",
            r#"fn partial(dma: rp1::Proc1DmaChannels) {
    let _channel = dma.ch2;
    let _ = dma.try_free();
}
fn active(mut dma: rp1::Proc1DmaChannels, mut src: rp1_hal::dma::Lease<'_>, mut dst: rp1_hal::dma::Lease<'_>) {
    let transfer = dma.ch0.try_start(&mut src, &mut dst).unwrap();
    let _ = dma.try_free();
    drop(transfer);
}
fn twice(dma: rp1::Proc1DmaChannels) {
    let _ = dma.try_free();
    let _ = dma.try_free();
}
fn main() {}
"#,
        ),
        (
            "ownership_private",
            r#"fn private_resources(p: rp1::Proc0Resources) {
    let _ = rp1::Proc0Pins { ..p.pins };
}
fn main() {}
"#,
        ),
        (
            "ownership_irq_sealed",
            r#"use rp1::__irq_proc0::{Declared, TIMER_0};
impl Declared for TIMER_0 {}
fn main() {}
"#,
        ),
        (
            "ownership_irq",
            r#"#[rp1_rt::interrupt(proc0)]
fn TIMER_0() {}
#[rp1_rt::interrupt(proc1)]
fn IO_BANK0() {}
#[rp1_rt::interrupt(proc1)]
fn TIMER_0() {}
#[rp1_rt::interrupt(proc1)]
fn SPI5() {}
mod duplicate {
    #[rp1_rt::interrupt(proc1)]
    fn TIMER_0() {}
}
#[rp1_rt::interrupt(proc1)]
fn SysTick() {}
mod systick {
    #[rp1_rt::interrupt(proc0)]
    fn SysTick() {}
    #[rp1_rt::interrupt(proc1)]
    fn SysTick() {}
}
fn systick_on_proc0(p: rp1::Proc0Resources) {
    let _ = p.systick;
}
fn main() {}
"#,
        ),
    ] {
        let path = dir.path().join(format!("{name}.rs"));
        fs::write(&path, format!("{harness}{body}")).unwrap();
        if let Ok(expected) = fs::read_to_string(format!("tests/ui-link/{name}.stderr")) {
            fs::write(
                path.with_extension("stderr"),
                expected.replace("$CASE", path.to_str().unwrap()).replace(
                    "$GENERATED",
                    dir.path().join("resources.inc").to_str().unwrap(),
                ),
            )
            .unwrap();
        }
        t.compile_fail(path);
    }
}

/// An entry builds its resources with its own core token: entries next to a nested `bind!()`
/// compile, and a `rp1` module that names proc0's resources for proc1 does not.
#[test]
fn entries_build_resources_with_their_core_token() {
    let dir = tempfile::tempdir().unwrap();
    let d = fixture();
    let generated = resources(&d, &[], &d.shm_layout().unwrap())
        .unwrap()
        .replace(
            r#"include_bytes!(concat!(env!("OUT_DIR"),"/rp1-app.dtbo"))"#,
            r#"b"""#,
        );
    fs::write(dir.path().join("resources.inc"), generated).unwrap();
    let board = r#"
type Word = [u32; 4];
mod types { pub type Word = super::Word; }
mod board {
    #![allow(dead_code)]
    include!("resources.inc");
"#;
    let entries = r#"
#[rp1_rt::entry(proc0)]
fn main0(_: rp1_rt::Proc0, _: rp1::Proc0Resources) -> ! { loop {} }
#[rp1_rt::entry(proc1)]
fn main1(_: rp1_rt::Proc1, _: rp1::Proc1Resources) -> ! { loop {} }
"#;
    let t = trybuild::TestCases::new();
    let nested = dir.path().join("entry_nested_pass.rs");
    fs::write(&nested, format!("{board}{entries}}}\nfn main() {{}}\n")).unwrap();
    t.pass(nested);
    let name = "entry_wrong_core_resources";
    let alias = dir.path().join(format!("{name}.rs"));
    fs::write(
        &alias,
        format!(
            "{board}}}\nmod rp1 {{\n    pub use crate::board::rp1::{{__Proc1Entry, Proc0Resources}};\n    \
             pub use crate::board::rp1::Proc0Resources as Proc1Resources;\n}}\n{entries}fn main() {{}}\n"
        ),
    )
    .unwrap();
    let expected = fs::read_to_string(format!("tests/ui-link/{name}.stderr")).unwrap();
    fs::write(
        alias.with_extension("stderr"),
        expected.replace("$CASE", alias.to_str().unwrap()).replace(
            "$GENERATED",
            dir.path().join("resources.inc").to_str().unwrap(),
        ),
    )
    .unwrap();
    t.compile_fail(alias);
}

#[test]
fn managed_serial_vectors_reject_application_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let d: Declaration = toml::from_str(
        r#"
[linux]
keep = {}
[proc0]
wait_timer = "ALARM1"
uart2 = { tx = 4, rx = 5 }
spi1 = { sck = 21, mosi = 20, miso = 19 }
i2c3 = { sda = 22, scl = 23 }
"#,
    )
    .unwrap();
    d.validate().unwrap();
    let generated = resources(&d, &[], &d.shm_layout().unwrap())
        .unwrap()
        .replace(
            r#"include_bytes!(concat!(env!("OUT_DIR"),"/rp1-app.dtbo"))"#,
            r#"b"""#,
        );
    let resources = dir.path().join("resources.inc");
    fs::write(&resources, generated).unwrap();
    let path = dir.path().join("managed_serial_irq.rs");
    fs::write(
        &path,
        r#"include!("resources.inc");
#[rp1_rt::interrupt(proc0)]
fn UART2() {}
#[rp1_rt::interrupt(proc0)]
fn SPI1() {}
#[rp1_rt::interrupt(proc0)]
fn I2C3() {}
fn main() {}
"#,
    )
    .unwrap();
    if let Ok(expected) = fs::read_to_string("tests/ui-link/managed_serial_irq.stderr") {
        fs::write(
            path.with_extension("stderr"),
            expected
                .replace("$CASE", path.to_str().unwrap())
                .replace("$GENERATED", resources.to_str().unwrap()),
        )
        .unwrap();
    }
    trybuild::TestCases::new().compile_fail(path);
}

/// `services.scmi = { core = "proc1" }`: the generated resources start proc1's server before its
/// `main`, and proc0's `start` takes the proof that proc1 was launched. The refusals that the
/// compiler makes, one case each: no `#[entry(proc1)]`, a `start` without a launched proc1, an
/// application handler on proc1's server line, the server handle on a core that does not serve.
#[test]
fn scmi_serving_core_is_wired_by_the_generated_code() {
    let dir = tempfile::tempdir().unwrap();
    let declare = |body: &str| {
        let d: Declaration = toml::from_str(body).unwrap();
        d.validate().unwrap();
        resources(&d, &[], &d.shm_layout().unwrap())
            .unwrap()
            .replace(
                r#"include_bytes!(concat!(env!("OUT_DIR"),"/rp1-app.dtbo"))"#,
                r#"b"""#,
            )
    };
    let proc1 = declare(
        "[services]\nscmi = { core = 'proc1', priority = 7 }\n[proc0]\nwait_timer = 'ALARM1'\n[proc1]\nwait_timer = 'ALARM2'",
    );
    for text in [
        "pub platform: ::rp1_hal::platform::Token<::rp1_rt::Proc1>,",
        "Scmi::<::rp1_rt::Proc1>::__start(::rp1_hal::scmi::Priority::Seven, &mut wait_timer) },\nwait_timer,",
        "unsafe fn new(_core: &::rp1_rt::Proc1) -> Self { let mut wait_timer = unsafe { ::rp1_hal::timer::WaitTimer::__bind::<2, 28, 1>(",
        "__keep_scmi_on_park(::rp1_rt::pac::Interrupt::IO_BANK1 as u8)",
        "} else {\n        // proc0 tells a waiting proc1 that this epoch's start will not finish.\n        unsafe { ::rp1_hal::scmi::__vector::proc0_parked() }",
        "InitError<::rp1_hal::platform::ScmiNotReady>",
        r#"export_name = "__rp1_scmi_relay")]
#[::rp1_rt::resident(isram)]"#,
        "::rp1_hal::scmi::__vector::proc0_relay()",
        r#"export_name = "__rp1_scmi_proc1_server")]
#[::rp1_rt::resident]
#[inline(never)]"#,
        "::rp1_hal::scmi::__vector::proc1_server()",
    ] {
        assert!(proc1.contains(text), "{text}");
    }
    let proc0 = declare("[proc0]\nwait_timer = 'ALARM1'");
    for text in [
        "pub platform: ::rp1_hal::platform::Token<::rp1_rt::Proc0>,",
        "::rp1_hal::scmi::Priority::Six) }",
    ] {
        assert!(proc0.contains(text), "{text}");
    }
    assert!(proc0.contains("unsafe fn __rp1_scmi_park() {}"));
    for absent in [
        "pub scmi:",
        "__vector",
        "__rp1_scmi_relay",
        "__keep_scmi_on_park",
    ] {
        assert!(!proc0.contains(absent), "{absent}");
    }
    assert_eq!(
        proc0,
        declare(
            "[services]\nscmi = { core = 'proc0', priority = 6 }\n[proc0]\nwait_timer = 'ALARM1'"
        ),
        "naming the default generates the same code"
    );
    // The vectors: rp1-hal's IRQ57 server stays bound unless proc1 serves; then the layout binds
    // IRQ57 to the relay and proc1's IO_BANK1 to proc1's server.
    let layout = |body: &str| {
        let d: Declaration = toml::from_str(body).unwrap();
        crate::custom_irq_assertions(&d).unwrap()
    };
    let bound = layout(
        "[services]\nscmi = { core = 'proc1' }\n[proc0]\nwait_timer = 'ALARM1'\n[proc1]\nwait_timer = 'ALARM2'",
    );
    assert!(bound.starts_with(
        "/* services.scmi core = \"proc1\": proc0's IRQ57 relays, proc1's IO_BANK1 serves. */\n\
         __rp1_p0_PROC_MISC = __rp1_scmi_relay;\n\
         __rp1_p1_IO_BANK1 = __rp1_scmi_proc1_server;\n"
    ));
    for default in ["", "[services]\nscmi = { core = 'proc0', priority = 7 }"] {
        let text = layout(default);
        assert!(
            !text.contains("PROC_MISC") && !text.contains("IO_BANK1"),
            "{text}"
        );
    }

    let t = trybuild::TestCases::new();
    let case = |name: &str, generated: &str, body: &str, pass: bool| {
        let resources = dir.path().join(format!("{name}.inc"));
        fs::write(&resources, generated).unwrap();
        let path = dir.path().join(format!("{name}.rs"));
        fs::write(&path, format!("include!(\"{name}.inc\");\n{body}")).unwrap();
        if pass {
            t.pass(&path);
            return;
        }
        if let Ok(expected) = fs::read_to_string(format!("tests/ui-link/{name}.stderr")) {
            fs::write(
                path.with_extension("stderr"),
                expected
                    .replace("$CASE", path.to_str().unwrap())
                    .replace("$GENERATED", resources.to_str().unwrap()),
            )
            .unwrap();
        }
        t.compile_fail(&path);
    };
    let main0 = "#[rp1_rt::entry(proc0)]
fn main0(mut core: rp1_rt::Proc0, mut p: rp1::Proc0Resources) -> ! {
    let prepared = rp1::platform::prepare(&mut core, p.platform).unwrap();
    let launched = p.proc1.launch(&mut core).unwrap();
    let sys: rp1_hal::platform::System<rp1_rt::Proc1> =
        prepared.start(launched, &mut p.wait_timer).unwrap();
    let _: &rp1_hal::scmi::ScmiRelay = &sys.scmi;
    loop {}
}
";
    let main1 = "#[rp1_rt::entry(proc1)]
fn main1(_core: rp1_rt::Proc1, p: rp1::Proc1Resources) -> ! {
    let _: Result<rp1_hal::scmi::Scmi<rp1_rt::Proc1>, rp1_hal::platform::ScmiNotReady> = p.scmi;
    loop {}
}
";
    case(
        "scmi_proc1_pass",
        &proc1,
        &format!("{main0}{main1}fn main() {{}}"),
        true,
    );
    case(
        "scmi_proc1_without_entry",
        &proc1,
        &format!("{main0}fn main() {{}}"),
        false,
    );
    case(
        "scmi_proc1_start_without_launch",
        &proc1,
        &format!(
            "{main1}fn start(mut core: rp1_rt::Proc0, p: rp1::Proc0Resources) {{
    let _ = rp1::platform::prepare(&mut core, p.platform).unwrap().start();
}}
fn main() {{}}
"
        ),
        false,
    );
    case(
        "scmi_proc1_line_handler",
        &proc1,
        &format!(
            "{main1}#[rp1_rt::interrupt(proc1)]\nfn IO_BANK1() {{}}\n#[rp1_rt::interrupt(proc0)]\nfn PROC_MISC() {{}}\nfn main() {{}}"
        ),
        false,
    );
    // proc0's park notification cancels the epoch's start: application code cannot send it.
    case(
        "scmi_park_hook_not_callable",
        &proc1,
        &format!("{main0}{main1}fn cancel() {{ rp1::__rp1_scmi_park(); }}\nfn main() {{}}"),
        false,
    );
    case(
        "scmi_proc0_no_proc1_server",
        &proc0,
        "fn handle(p: rp1::Proc1Resources) {
    let _ = p.scmi;
}
fn relay(sys: rp1_hal::platform::System) {
    let _ = sys.scmi.relays();
}
fn main() {}
",
        false,
    );
}

#[test]
fn exported_rpc_matches_independent_registration() {
    #[derive(Clone, Copy, rp1_proto::Message)]
    #[repr(C)]
    #[message(name = "acme.Target.v1")]
    struct Target {
        position: i32,
        velocity: i32,
    }
    rp1_proto::messages!(Types = ["Word" => Target, "Pong" => u32]);
    let mut d = named(PING);
    d.types.clear();
    assert!(d.shm_layout().is_err());
    d.types.extend(
        crate::message_types::<Types>()
            .unwrap()
            .into_iter()
            .map(|(key, value)| (key.into(), value)),
    );
    let (body, note) = fragment(&d);
    let overlay = crate::generate("fixture", "0.1.0", &d, [0x45; 32], [0x67; 20]).unwrap();
    assert_eq!(note, overlay.note);
    let fields: Vec<_> = rp1_proto::note::Note::parse(&note)
        .unwrap()
        .records()
        .map(std::result::Result::unwrap)
        .filter(|r| r.kind == rp1_proto::note::SHM_REGION)
        .map(|r| &r.value[20..36])
        .collect();
    // Little-endian element size, depth and ID in request/reply order.
    assert_eq!(
        fields,
        [
            &[
                8, 0, 0, 0, 1, 0, 0, 0, 0x35, 0x0d, 0x85, 0x0c, 0x61, 0x9b, 0xe6, 0xe2
            ][..],
            &[
                4, 0, 0, 0, 1, 0, 0, 0, 0xd1, 0x26, 0x85, 0x3e, 0x19, 0xdf, 0x2b, 0x4d
            ][..],
        ]
    );
    let digest: [u8; 32] = Sha256::digest(&note).into();
    assert!(body.contains(&format!("DIGEST: [u8; 32] = {digest:?}")));
    assert!(body.contains("elem_size: 8, depth: 1, type_id: 0xe2e69b610c850d35"));
    assert!(body.contains("elem_size: 4, depth: 1, type_id: 0x4d2bdf193e8526d1"));

    d.types.insert(
        "Word".into(),
        TypeInfo {
            size: 8,
            id: 0xe2e69b610c850d35,
        },
    );
    d.types.insert(
        "Pong".into(),
        TypeInfo {
            size: 4,
            id: 0x4d2bdf193e8526d1,
        },
    );
    assert_eq!((body, note), fragment(&d));
    let manual = crate::generate("fixture", "0.1.0", &d, [0x45; 32], [0x67; 20]).unwrap();
    assert_eq!(manual.dts, overlay.dts);
}
