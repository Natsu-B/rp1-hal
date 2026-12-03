//! Generate the firmware's typed endpoints from the layout also encoded in the ELF note.

use crate::{
    Result,
    metadata::{Declaration, Endpoint, Pair, ShmLayout},
};
use rp1_proto::note::{ShmKind, ShmRegion, Writer};
use sha2::{Digest, Sha256};
use std::fmt::Write;

pub(crate) fn generate(
    declaration: &Declaration,
    shm: &ShmLayout<'_>,
    note: &[u8],
    wake: Option<rp1_proto::note::LinkWake>,
) -> Result<String> {
    let irq_link = wake.is_some();
    let mut output = if !irq_link {
        String::from(
            "use ::rp1_hal::platform::Pcie;\n\
             use ::rp1_link::{self as transport, EnableError, Message, OpenError};\n\
             use ::rp1_link::generated::{self, ShmArea, ShmKind, ShmRegion};\n",
        )
    } else {
        let mut imports = String::from("use ::rp1_link::generated::{ShmArea, ShmRegion};\n");
        let startup = wake.is_some_and(|wake| wake.startup_doorbell.is_some());
        if startup {
            imports.push_str("use ::rp1_hal::platform::Pcie;\n");
        }
        if startup || !shm.regions.is_empty() {
            imports.push_str("use ::rp1_link::generated;\n");
        }
        if !shm.regions.is_empty() {
            imports.push_str("use ::rp1_link::{self as transport, Message, OpenError};\nuse ::rp1_link::generated::ShmKind;\n");
        }
        imports
    };
    let visibility = if irq_link { "pub " } else { "" };
    let area = shm.area;
    let regions = shm
        .regions
        .iter()
        .map(|r| r.wire())
        .collect::<Result<Vec<_>>>()?;
    let count = regions.len();
    let digest: [u8; 32] = Sha256::digest(note).into();
    writeln!(
        output,
        "{visibility}const AREA: ShmArea = ShmArea {{ size: {}, handoff: {:#x}, sram_end: {:#x}, phys: {:#x} }};\n\
         {visibility}const DIGEST: [u8; 32] = {digest:?};\n\
         {visibility}const REGIONS: [ShmRegion<'static>; {count}] = [",
        area.size, area.handoff, area.sram_end, area.phys
    )?;
    for region in &regions {
        write_region(&mut output, region)?;
    }
    output.push_str("];\n");
    if !irq_link {
        // Only these pairs and the digest need to occupy firmware memory.
        writeln!(
            output,
            "const SRAM_RANGES: [(u16, u16); {count}] = {{\n\
         let mut ranges = [(0, 0); {count}];\n\
         let mut i = 0;\n\
         while i < {count} {{\n\
             ranges[i] = (REGIONS[i].sram_offset, REGIONS[i].sram_len);\n\
             i += 1;\n\
         }}\n\
         ranges\n}};"
        )?;
    }
    if let Some(wake) = wake {
        if let Some(pin) = wake.startup_doorbell {
            let required_caps = wake.required_caps;
            writeln!(
                output,
                "/// Wait for Linux to request startup, with a fresh timeout for the window transaction.\n\
                 pub fn enable_on_request(pcie: &mut Pcie, startup_doorbell: &mut super::proc0_irq::IO_BANK0, timeout: ::rp1_hal::timer::Duration) -> Result<u32, ::rp1_link::StartupEnableError> {{\n\
                     let layout = generated::StartupLayout {{ area: AREA, regions: &REGIONS, digest: &DIGEST, required_caps: {required_caps} }};\n\
                     unsafe {{ generated::enable_v3_on_request(pcie, startup_doorbell, timeout, layout, || ::rp1_link::notify::__kick_startup_owner::<{pin}, {}>()) }}\n\
                 }}\n\
                 /// Wait for the startup doorbell and commit the link result by `end`.\n\
                 pub fn enable(pcie: &mut Pcie, startup_doorbell: &mut super::proc0_irq::IO_BANK0, context: &mut ::rp1_hal::timer::WaitContext<'_>, end: ::rp1_hal::timer::Deadline) -> Result<u32, ::rp1_link::StartupEnableError> {{\n\
                     let layout = generated::StartupLayout {{ area: AREA, regions: &REGIONS, digest: &DIGEST, required_caps: {required_caps} }};\n\
                     unsafe {{ generated::enable_v3(pcie, startup_doorbell, context, end, layout, || ::rp1_link::notify::__kick_startup_owner::<{pin}, {}>()) }}\n\
                 }}",
                wake.owner, wake.owner
            )?;
        }
    } else {
        output.push_str(
            "/// Map and publish the declared reservation in response to Linux's request.\n\
             pub fn try_enable(pcie: &mut Pcie) -> Result<u32, EnableError> {\n\
                 unsafe { generated::try_enable(pcie, AREA, &SRAM_RANGES, &DIGEST) }\n\
             }\n\
             /// Wait for Linux's request and publish Ready. The alarm and its matching disabled\n\
             /// NVIC line must be idle. Call in thread mode with IRQs enabled. The alarm\n\
             /// rechecks requests from older clients every 10 ms until startup completes.\n\
             pub fn enable<const N: u8, const IRQ: u8>(pcie: &mut Pcie, alarm: &mut ::rp1_hal::timer::Alarm<N>, line: &mut ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::AlarmIrq<N>, IRQ, 0>) -> Result<u32, EnableError> {\n\
                 generated::enable(alarm, line, || try_enable(pcie))\n\
             }\n",
        );
        // The lab's pre-publication window test exists only in the images whose build script
        // asks for it, so no other firmware refers to rp1-link's probe mapping. Otherwise the
        // item is configured out and the generated lines stay where they are.
        let probe = if declaration.map_probe {
            "#[doc(hidden)]"
        } else {
            "#[cfg(any())]"
        };
        writeln!(
            output,
            "{probe}\n\
             pub fn __map_for_probe(pcie: &mut Pcie) -> Result<u32, EnableError> {{\n\
                 unsafe {{ generated::map_probe(pcie, AREA) }}\n\
             }}"
        )?;
    }
    for (index, r) in regions.iter().enumerate() {
        let ty = type_path(r.type_name);
        writeln!(
            output,
            "const _: () = assert!(::core::mem::size_of::<{ty}>() == REGIONS[{index}].elem_size as usize, {:?});\n\
             const _: () = assert!(<{ty} as Message>::TYPE_ID == REGIONS[{index}].type_id, {:?});",
            format!(
                "SHM region {} has a Rust type size different from its registration",
                r.name
            ),
            format!(
                "SHM region {} has a Rust TYPE_ID different from its registration",
                r.name
            )
        )?;
    }
    let aliases = aliases(&shm.endpoints)?;
    for (endpoint, alias) in shm.endpoints.iter().zip(&aliases) {
        let ty = match endpoint.pair {
            Some(pair) => pair_type(
                pair,
                &regions[endpoint.first],
                &regions[endpoint.first + 1],
                irq_link,
            ),
            None => endpoint_type(&regions[endpoint.first], irq_link),
        };
        writeln!(output, "pub type {alias} = {ty};")?;
    }
    for core in 0..2u8 {
        let owned: Vec<_> = shm
            .endpoints
            .iter()
            .zip(&aliases)
            .filter(|(endpoint, _)| regions[endpoint.first].core == core + 1)
            .collect();
        if !owned.is_empty() {
            let irq = shm
                .regions
                .iter()
                .any(|region| region.receives_doorbell(core, declaration.credit_wake()));
            write_core(&mut output, core, &regions, &owned, irq, irq_link)?;
        }
    }
    Ok(output)
}

fn write_region(output: &mut String, r: &ShmRegion<'_>) -> Result<()> {
    let kind = match r.kind {
        ShmKind::RingToLinux => "ShmKind::RingToLinux".to_owned(),
        ShmKind::RingToRp1 => "ShmKind::RingToRp1".to_owned(),
        ShmKind::Block { writer } => {
            format!("ShmKind::Block {{ writer: generated::Writer::{writer:?} }}")
        }
    };
    writeln!(
        output,
        "ShmRegion {{ kind: {kind}, core: {}, notify_irq: {}, overwrite: {},\n\
         ddr_offset: {:#x}, ddr_len: {:#x}, sram_offset: {:#x}, sram_len: {:#x},\n\
         elem_size: {}, depth: {}, type_id: {:#x}, name: {:?}, type_name: {:?} }},",
        r.core,
        r.notify_irq,
        r.overwrite,
        r.ddr_offset,
        r.ddr_len,
        r.sram_offset,
        r.sram_len,
        r.elem_size,
        r.depth,
        r.type_id,
        r.name,
        r.type_name
    )?;
    Ok(())
}

/// The endpoint type of `r`, with its notifier: what the field of `ProcNLink` holds.
fn endpoint_type(r: &ShmRegion<'_>, v3: bool) -> String {
    let ty = type_path(r.type_name);
    let core = r.core - 1;
    match (r.kind, r.notify_irq) {
        (ShmKind::RingToLinux, false) => format!("transport::RingTx<{ty}>"),
        (ShmKind::RingToLinux, true) => {
            format!("transport::RingTx<{ty}, {}>", tx_notifier(v3))
        }
        (ShmKind::RingToRp1, false) => format!("transport::RingRx<{ty}>"),
        (ShmKind::RingToRp1, true) => format!("transport::RingRx<{ty}, {}>", rx_notifier(core, v3)),
        (ShmKind::Block { .. }, _) => format!("transport::Block<{ty}>"),
    }
}

fn pair_type(pair: Pair, down: &ShmRegion<'_>, up: &ShmRegion<'_>, v3: bool) -> String {
    let (kind, first, second) = match pair {
        Pair::Channel => ("Channel", up, down),
        Pair::Rpc => ("Server", down, up),
    };
    let ty = type_path(first.type_name);
    let peer = type_path(second.type_name);
    let mut args = format!("{ty}, {peer}");
    if up.notify_irq {
        write!(args, ", {}", tx_notifier(v3)).unwrap();
    } else if down.notify_irq {
        args.push_str(", transport::notify::Poll");
    }
    if down.notify_irq {
        let core = down.core - 1;
        write!(args, ", {}", rx_notifier(core, v3)).unwrap();
    }
    format!("transport::{kind}<{args}>")
}

fn tx_notifier(v3: bool) -> &'static str {
    if v3 {
        "transport::notify::TicketIrq"
    } else {
        "transport::notify::HostIrq"
    }
}

fn rx_notifier(core: u8, v3: bool) -> String {
    if v3 {
        format!("super::WakeDoorbell{core}")
    } else {
        format!("super::Doorbell{core}")
    }
}

fn attach_call(r: &ShmRegion<'_>, index: usize, v3: bool, rpc: bool, direct: bool) -> String {
    match (r.kind, v3 && r.notify_irq) {
        (ShmKind::RingToLinux, true) => format!("ring_tx_v3(REGIONS[{index}], {rpc})"),
        (ShmKind::RingToRp1, true) => format!("ring_rx_v3(REGIONS[{index}], {rpc}, {direct})"),
        (ShmKind::RingToLinux, false) => format!("ring_tx(REGIONS[{index}])"),
        (ShmKind::RingToRp1, false) => format!("ring_rx(REGIONS[{index}])"),
        (ShmKind::Block { .. }, _) => format!("block(REGIONS[{index}])"),
    }
}

/// Names the generated link module already uses, which an alias must not take.
const RESERVED_ALIASES: [&str; 11] = [
    "Pcie",
    "EnableError",
    "Message",
    "OpenError",
    "ShmArea",
    "ShmKind",
    "ShmRegion",
    "Proc0Link",
    "Proc0LinkInit",
    "Proc1Link",
    "Proc1LinkInit",
];

/// The type alias of each region: its name in UpperCamelCase (`wide_64` -> `Wide64`).
fn aliases(regions: &[Endpoint<'_>]) -> Result<Vec<String>> {
    let mut aliases: Vec<String> = Vec::new();
    for r in regions {
        let alias: String = r
            .name
            .split('_')
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_ascii_uppercase().to_string() + chars.as_str()
                })
            })
            .collect();
        if RESERVED_ALIASES.contains(&alias.as_str()) {
            return Err(format!(
                "SHM name {:?} gives the type alias {alias}, which the generated code uses; \
                 rename this region",
                r.name
            )
            .into());
        }
        if let Some(other) = aliases.iter().position(|a| *a == alias) {
            return Err(format!(
                "SHM names {:?} and {:?} both give the type alias {alias}; rename one",
                regions[other].name, r.name
            )
            .into());
        }
        aliases.push(alias);
    }
    Ok(aliases)
}

fn write_core(
    output: &mut String,
    core: u8,
    regions: &[ShmRegion<'_>],
    endpoints: &[(&Endpoint<'_>, &String)],
    doorbell: bool,
    v3: bool,
) -> Result<()> {
    writeln!(
        output,
        "/// Attached endpoints owned by proc{core}.\npub struct Proc{core}Link {{"
    )?;
    for &(endpoint, alias) in endpoints {
        if let ShmKind::Block { writer } = regions[endpoint.first].kind {
            let owner = match writer {
                Writer::Rp1 => "RP1",
                Writer::Linux => "Linux",
                Writer::Both => "the peer holding writer ownership",
            };
            writeln!(
                output,
                "/// Block whose writer is {owner}. See [`transport::Block::write`]."
            )?;
        }
        writeln!(output, "pub {}: {alias},", field_name(endpoint.name)?)?;
    }
    writeln!(
        output,
        "}}\n\
         /// The owning core's one right to attach these endpoints.\n\
         pub struct Proc{core}LinkInit {{ _core: ::core::marker::PhantomData<*mut ()> }}\n\
         impl Proc{core}LinkInit {{\n\
         pub(super) const fn new() -> Self {{ Self {{ _core: ::core::marker::PhantomData }} }}",
    )?;
    let irq_arg = doorbell.then(|| format!("irq: &mut super::proc{core}_irq::IO_BANK0"));
    if v3 {
        let (irq_arg, irq_prefix, enable) = match &irq_arg {
            Some(arg) => (arg.as_str(), format!("{arg}, "), "irq.enable();"),
            None => ("", String::new(), ""),
        };
        writeln!(
            output,
            "/// Sleep in thread mode until proc0 publishes the startup result.\n\
             pub fn open(self{comma}{irq_arg}) -> Result<Proc{core}Link, ::rp1_link::OpenUntilError> {{\n\
                 {enable}\n\
                 generated::open_v3(self, Self::try_open)\n\
             }}\n\
             /// Wait for the window using this core's one-shot deadline.\n\
             pub fn open_until(self, {irq_prefix}context: &mut ::rp1_hal::timer::WaitContext<'_>, end: ::rp1_hal::timer::Deadline) -> Result<Proc{core}Link, ::rp1_link::OpenUntilError> {{\n\
                 {enable}\n\
                 generated::open_until(self, context, end, Self::try_open)\n\
             }}",
            comma = if doorbell { ", " } else { "" },
        )?;
    } else if let Some(irq_arg) = irq_arg {
        writeln!(
            output,
            "/// Enable the doorbell and sleep in thread mode until proc0 publishes the window.\n\
             /// A custom IO_BANK0 handler must acknowledge the doorbell and signal an event.\n\
             pub fn open(self, {irq_arg}) -> Result<Proc{core}Link, OpenError<::core::convert::Infallible>> {{\n\
                 irq.enable();\n\
                 generated::open(self, Self::try_open)\n\
             }}"
        )?;
    } else {
        writeln!(
            output,
            "/// Sleep until proc0 publishes the window. The attached rings can be polled.\n\
             pub fn open(self) -> Result<Proc{core}Link, OpenError<::core::convert::Infallible>> {{\n\
                 generated::open(self, Self::try_open)\n\
             }}"
        )?;
    }
    writeln!(
        output,
        "/// The token can be retried while pending. A lost window requires an RP1 reload.\n\
         /// A doorbell ring is armed when this returns: give it to its handler, then raise the doorbell once ([`transport::RingRx`]).\n\
         pub fn try_open(self) -> Result<Proc{core}Link, OpenError<Self>> {{\n\
         let attach = || Ok(Proc{core}Link {{"
    )?;
    for &(endpoint, _) in endpoints {
        let index = endpoint.first;
        let field = field_name(endpoint.name)?;
        match endpoint.pair {
            Some(pair) => {
                let constructor = match pair {
                    Pair::Channel => "channel",
                    Pair::Rpc => "server",
                };
                let up = index + 1;
                let rpc = pair == Pair::Rpc;
                let tx = attach_call(&regions[up], up, v3, rpc, false);
                let rx = attach_call(
                    &regions[index],
                    index,
                    v3,
                    rpc,
                    rpc && regions[up].notify_irq,
                );
                writeln!(
                    output,
                    "{field}: generated::{constructor}(unsafe {{ generated::{tx} }}?, unsafe {{ generated::{rx} }}?),"
                )?;
            }
            None => {
                let attach = attach_call(&regions[index], index, v3, false, false);
                writeln!(output, "{field}: unsafe {{ generated::{attach} }}?,")?;
            }
        }
    }
    output.push_str("});\nunsafe { generated::try_open(self, attach) }\n}\n}\n");
    Ok(())
}

fn field_name(name: &str) -> Result<String> {
    let field = match name {
        "crate" | "self" | "super" => {
            return Err(
                format!("SHM name {name:?} cannot be a Rust field; rename this region").into(),
            );
        }
        "abstract" | "as" | "async" | "await" | "become" | "box" | "break" | "const"
        | "continue" | "do" | "dyn" | "else" | "enum" | "extern" | "false" | "final" | "fn"
        | "for" | "gen" | "if" | "impl" | "in" | "let" | "loop" | "macro" | "match" | "mod"
        | "move" | "mut" | "override" | "priv" | "pub" | "ref" | "return" | "static" | "struct"
        | "trait" | "true" | "try" | "type" | "typeof" | "unsafe" | "unsized" | "use"
        | "virtual" | "where" | "while" | "yield" => format!("r#{name}"),
        _ => name.to_owned(),
    };
    Ok(field)
}

fn type_path(name: &str) -> String {
    if name.starts_with("crate::") || name.starts_with("::") {
        name.to_owned()
    } else if name.contains("::") {
        format!("::{name}")
    } else {
        format!("crate::{name}")
    }
}

#[cfg(test)]
mod tests;
