use trace::Trace;
rp1_build::messages!(Types = [Trace]);

use std::{env, fs, path::PathBuf};

#[path = "trace.rs"]
#[allow(dead_code)]
mod trace;

fn main() {
    println!("cargo::rerun-if-env-changed=RP1_BASELINE_ALARM");
    let profile = env::var("RP1_BASELINE_ALARM").unwrap_or_else(|_| "1:1".into());
    let (core, alarm) = match profile.as_str() {
        "0:0" => (0, 0),
        "0:1" => (0, 1),
        "1:0" => (1, 0),
        "1:1" => (1, 1),
        "1:2" => (1, 2),
        _ => panic!("expected proc:alarm for a V7 timer assignment"),
    };
    let (other, timeout) = (1 - core, if alarm == 0 { 1 } else { 0 });
    let wait0 = if core == 0 || alarm == 1 { timeout } else { 1 };
    let resource = |owner| {
        if owner == core {
            format!("gpio = [13, 23]\ntimer = [\"ALARM{alarm}\"]")
        } else {
            String::new()
        }
    };
    let (proc0, proc1) = (resource(0), resource(1));
    let version = env!("CARGO_PKG_VERSION");
    let manifest = format!(
        r#"
[package]
name = "motor-irq-baseline"
version = "{version}"

[package.metadata.rp1]
startup_doorbell = 26
board = "rpi-cm5"
clock = {{ authority = "rp1", clk_sys_hz = 200000000 }}
log = {{ sink = "uart0", baudrate = 115200 }}

[package.metadata.rp1.proc0]
wait_timer = "ALARM{wait0}"
{proc0}

[package.metadata.rp1.proc1]
doorbell = 27
host_irq = true
{proc1}

[[package.metadata.rp1.shm]]
name = "trace"
kind = "block"
core = "proc{core}"
type = "Trace"
writer = "rp1"
"#
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let declaration = out.join("baseline.toml");
    fs::write(&declaration, manifest).unwrap();
    fs::write(
        out.join("alarm.rs"),
        format!("baseline!({core}, proc{core}, proc{other}, {alarm}, {}, TIMER_{alarm}, TIMER_ALARM{alarm}, Proc{core}Resources, Proc{other}Resources);", 26 + alarm),
    )
    .unwrap();
    rp1_build::configure_with_manifest(&declaration, &rp1_build::message_types::<Types>().unwrap())
        .unwrap();
}
