//! The generated `rp1` module (`OUT_DIR/rp1.rs`): the NOTE and overlay statics, each core's
//! interrupt handlers, resource types and `ProcNResources`, the platform and log modules.
//!
//! Each generated item has its own function. Items that become `ProcNResources` fields return
//! [`Field`]s, which keep a field's declaration and its initializer together.
use crate::{
    Result, board, driver_irq, link, metadata, safety, scmi_code, scmi_priority, wait_alarm, wire,
};
use std::fmt::Write as _;

/// A field of `ProcNResources`: its declaration in the struct and its initializer in `new()`.
struct Field {
    decl: String,
    init: String,
    step: Step,
}

impl Field {
    fn new(decl: impl Into<String>, init: impl Into<String>, step: Step) -> Self {
        Self {
            decl: decl.into(),
            init: init.into(),
            step,
        }
    }
}

/// When `ProcNResources::new()` initializes a field. The struct declares the fields in the
/// order they are collected; `new()` initializes them by step, and in that order within a step.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    /// Pins, IRQ bindings, timers, SysTick and the safety outputs.
    Bindings,
    /// The wait timer, which binds its alarm.
    WaitTimer,
    /// The DMA pool, instances, link and platform tokens.
    Tokens,
    /// proc1's SCMI server: last, once the other resources exist. It borrows the wait timer,
    /// which `new()` binds before the struct for it ...
    ScmiServer,
    /// ... and then moves into the struct.
    AfterScmiServer,
}

/// What one core's generated items depend on.
struct CoreContext<'a> {
    d: &'a metadata::Declaration,
    index: usize,
    c: &'a metadata::Core,
    has_link: bool,
    /// Startup doorbell pin that this core's IO_BANK0 handler serves.
    startup_pin: Option<u8>,
    /// proc1 kicks proc0's startup wait from its IO_BANK0 handler.
    owner_kick: bool,
    /// rp1-build generates this core's IO_BANK0 handler: a data doorbell (not a custom
    /// handler) or the startup doorbell is served on it. Not the application doorbell pin
    /// (`c.doorbell`).
    generates_bank0_handler: bool,
    /// The application's IO_BANK0 handler is called from the generated one.
    user_bank0: bool,
    wait_alarm: Option<u8>,
    /// proc1 serves SCMI: its server starts in `new()`.
    scmi_start: bool,
    /// Driver IRQ lines that rp1-hal handles on this core.
    managed: Vec<(&'static driver_irq::DriverIrq, &'static board::VerifiedIrq)>,
    /// This core owns the DMA completion IRQ.
    dma_irq: bool,
}

impl<'a> CoreContext<'a> {
    fn new(
        d: &'a metadata::Declaration,
        shm: &metadata::ShmLayout<'_>,
        index: usize,
        dma_owner: Option<usize>,
    ) -> Result<Self> {
        let c = [&d.proc0, &d.proc1][index];
        let has_link = shm
            .regions
            .iter()
            .any(|r| usize::from(r.core()) == index + 1);
        let data_bell = !c.custom_doorbell_handler
            && shm
                .regions
                .iter()
                .any(|r| r.receives_doorbell(index as u8, d.credit_wake()));
        let startup_pin = d.startup_doorbell.filter(|_| index == 0 || c.host_irq);
        let mut managed = Vec::new();
        for irq in driver_irq::DRIVERS {
            if let Some(line) = irq.line(index)?
                && irq.is_managed(c)
            {
                managed.push((irq, line));
            }
        }
        Ok(Self {
            d,
            index,
            c,
            has_link,
            startup_pin,
            owner_kick: index == 1 && startup_pin.is_some(),
            generates_bank0_handler: data_bell || startup_pin.is_some(),
            user_bank0: c.custom_doorbell_handler || !c.gpio_irq.is_empty(),
            wait_alarm: wait_alarm(c),
            scmi_start: index == 1 && d.scmi_core() == 1,
            managed,
            dma_irq: dma_owner == Some(index),
        })
    }

    /// The `WaitTimer::__bind` expression for this core's wait alarm.
    fn bind_wait_timer(&self, alarm: u8) -> Result<String> {
        let index = self.index;
        Ok(format!(
            "unsafe {{ ::rp1_hal::timer::WaitTimer::__bind::<{alarm}, {}, {index}>(\n\
                ::rp1_hal::timer::Alarm::new(), ::rp1_rt::interrupt::Binding::new()) }}",
            board::alarm_irq(index, alarm)?
        ))
    }
}

pub(crate) fn resources(
    d: &metadata::Declaration,
    note: &[u8],
    shm: &metadata::ShmLayout<'_>,
) -> Result<String> {
    let dma_owner = driver_irq::dma_irq_owner(d)?;
    let elf_note = wire::elf_note(note);
    let mut s = format!(
        "pub mod rp1 {{\n#[used] #[unsafe(link_section = \".note.rp1\")] static NOTE: [u8;{}] = {:?};\n#[used] #[unsafe(link_section = \".rp1.dtbo\")] static OVERLAY: [u8;include_bytes!(concat!(env!(\"OUT_DIR\"),\"/rp1-app.dtbo\")).len()] = *include_bytes!(concat!(env!(\"OUT_DIR\"),\"/rp1-app.dtbo\"));\n",
        elf_note.len(),
        elf_note
    );
    let safety = d
        .safety
        .as_ref()
        .map(|safety| safety::generate(safety, d))
        .transpose()?;
    let wake = d.wake_config(shm);
    if wake.is_some() {
        s.push_str("const _: () = ::rp1_rt::status::__REQUIRES_LINK_WAKE;\n");
        s.push_str("pub mod link {\n");
        s.push_str(&link::generate(d, shm, note, wake)?);
        s.push_str("}\n");
    }
    for index in 0..2 {
        s.push_str(&doorbell_types(d, shm, index)?);
    }
    for index in 0..2 {
        let core = CoreContext::new(d, shm, index, dma_owner)?;
        s.push_str(&bank0_handler(&core)?);
        s.push_str(&wait_timer_handler(&core)?);
        s.push_str(&driver_handlers(&core)?);
        s.push_str(&dma_handler(&core));
        let (pool, dma_pool) = dma_pool(&core)?;
        s.push_str(&pool);
        // Instances come as bundles of their token and pins; `pins` keeps the rest.
        let instances = core
            .c
            .instances
            .iter()
            .map(|(name, instance)| instance_resource(&mut s, &core, name, instance))
            .collect::<Result<Vec<_>>>()?;
        let lines = irq_lines(&core);
        let mut fields = vec![pins(
            &mut s,
            &core,
            &instances,
            safety.as_ref().map_or(&[][..], |safety| &safety.pins),
        )?];
        s.push_str(&irq_admission_module(&core, &lines)?);
        s.push_str(&irq_bindings_module(&core, &lines)?);
        fields.push(irq(&mut s, &core, &lines)?);
        fields.extend(timers(&core)?);
        if let Some(safety) = &safety {
            let (decl, init) = &safety.fields[index];
            fields.push(Field::new(decl, init, Step::Bindings));
        }
        fields.extend(dma_pool);
        fields.extend(instances.into_iter().map(|instance| instance.field));
        fields.extend(link_and_platform(&core));
        s.push_str(&resources_struct(&core, wake, fields)?);
    }
    s.push_str(&platform_module(d));
    match &safety {
        Some(safety) => s.push_str(&safety.module),
        None => s.push_str("::rp1_rt::__safety_undeclared!();\n"),
    }
    s.push_str(&log_module(d));
    s.push_str(scmi_code(d));
    s.push_str("}\n");
    Ok(s)
}

/// `DoorbellN`, and `WakeDoorbellN` when a region wakes this core through it.
fn doorbell_types(
    d: &metadata::Declaration,
    shm: &metadata::ShmLayout<'_>,
    index: usize,
) -> Result<String> {
    let mut s = String::new();
    let c = [&d.proc0, &d.proc1][index];
    if let Some(pin) = c.doorbell {
        s.push_str(&format!(
            "/// proc{index}'s doorbell, which Linux rings (`doorbell = {pin}`).\n\
             pub type Doorbell{index} = ::rp1_link::notify::Doorbell<{pin}, {index}>;\n"
        ));
        if shm
            .regions
            .iter()
            .any(|r| r.receives_doorbell(index as u8, d.credit_wake()))
        {
            writeln!(
                s,
                "pub type WakeDoorbell{index} = ::rp1_link::notify::WakeDoorbell<{pin}, {index}>;"
            )?;
        }
    }
    Ok(s)
}

/// The generated IO_BANK0 handler: the startup doorbell, the data doorbell, then the
/// application's handler when one of its sources is pending.
fn bank0_handler(core: &CoreContext<'_>) -> Result<String> {
    let mut s = String::new();
    if !core.generates_bank0_handler {
        return Ok(s);
    }
    let CoreContext { index, c, .. } = *core;
    writeln!(
        s,
        "#[unsafe(export_name = \"__rp1_p{index}_IO_BANK0\")]\n\
         #[unsafe(link_section = \".isram.text.__rp1_p{index}_IO_BANK0\")]\n\
         unsafe extern \"C\" fn doorbell_proc{index}() {{"
    )?;
    if let Some(pin) = core.startup_pin {
        if core.owner_kick {
            writeln!(
                s,
                "unsafe {{ ::rp1_link::notify::__startup_owner_irq::<{pin}>() }};"
            )?;
        } else {
            writeln!(
                s,
                "unsafe {{ ::rp1_link::notify::Doorbell::<{pin}, 0>::new() }}.ack_and_signal();"
            )?;
        }
    }
    if c.doorbell.is_some() && !c.custom_doorbell_handler {
        writeln!(s, "unsafe {{ Doorbell{index}::new() }}.ack_and_signal();")?;
    }
    if core.user_bank0 {
        let mut pending = Vec::new();
        if !c.gpio_irq.is_empty() {
            let mask = c.gpio_irq.iter().fold(0u32, |mask, pin| mask | (1 << pin));
            pending.push(format!(
                "unsafe {{ ::rp1_hal::gpio::__irq_pending::<{index}>({mask:#x}) }}"
            ));
        }
        if c.custom_doorbell_handler {
            pending.push(format!("unsafe {{ Doorbell{index}::new() }}.is_pending()"));
        }
        writeln!(
            s,
            "unsafe extern \"C\" {{ fn __rp1_p{index}_IO_BANK0_user(); }}\n\
             if {} {{ unsafe {{ __rp1_p{index}_IO_BANK0_user() }}; }}",
            pending.join(" || ")
        )?;
    }
    s.push_str("}\n");
    Ok(s)
}

/// The wait timer's alarm handler. When proc1 serves SCMI, the vector goes to the SCMI wait
/// dispatcher, which calls this handler under another name ([`crate::scmi_vectors`]).
fn wait_timer_handler(core: &CoreContext<'_>) -> Result<String> {
    let mut s = String::new();
    let index = core.index;
    if let Some(alarm) = core.wait_alarm {
        let dispatcher = if core.d.scmi_core() == 1 {
            board::scmi_wait_dispatcher(index, alarm)
        } else {
            format!("__rp1_p{index}_TIMER_{alarm}")
        };
        writeln!(
            s,
            "#[unsafe(export_name = \"{dispatcher}\")]\n\
            #[unsafe(link_section = \".isram.text.__rp1_p{index}_TIMER_{alarm}\")]\n\
            unsafe extern \"C\" fn wait_timer_proc{index}() {{\n\
                unsafe {{ ::rp1_hal::timer::WaitTimer::__on_interrupt::<{alarm}>() }};\n\
            }}"
        )?;
    }
    Ok(s)
}

/// The handlers of the driver IRQ lines that rp1-hal manages on this core.
fn driver_handlers(core: &CoreContext<'_>) -> Result<String> {
    let mut s = String::new();
    let index = core.index;
    for (irq, line) in &core.managed {
        let vector = line.name;
        let module = irq.module;
        let instance = irq.handler_stem(line);
        let n = irq.number(line)?;
        writeln!(
            s,
            "#[unsafe(export_name = \"__rp1_p{index}_{vector}\")]\n\
            #[unsafe(link_section = \".isram.text.__rp1_p{index}_{vector}\")]\n\
            unsafe extern \"C\" fn {instance}_wait_proc{index}() {{\n\
                unsafe {{ ::rp1_hal::{module}::__on_interrupt::<{n}, {index}>() }};\n\
            }}"
        )?;
    }
    Ok(s)
}

/// The DMA completion handler, on the core that owns the DMA IRQ.
fn dma_handler(core: &CoreContext<'_>) -> String {
    let index = core.index;
    if !core.dma_irq {
        return String::new();
    }
    format!(
        "#[unsafe(export_name = \"__rp1_p{index}_DMA\")]\n\
         #[unsafe(link_section = \".isram.text.__rp1_p{index}_DMA\")]\n\
         unsafe extern \"C\" fn dma_wait_proc{index}() {{\n\
             unsafe {{ ::rp1_hal::dma::Irq::<{index}>::__on_interrupt() }};\n\
         }}\n"
    )
}

/// The declared DMA pool's shared-SRAM static and its `dma_pool` field.
fn dma_pool(core: &CoreContext<'_>) -> Result<(String, Option<Field>)> {
    let index = core.index;
    let pool = core
        .c
        .instances
        .get("dma")
        .and_then(|instance| match instance {
            metadata::Instance::Dma(dma) => dma.pool,
            _ => None,
        });
    let Some(metadata::DmaPool { slots, bytes }) = pool else {
        return Ok((String::new(), None));
    };
    let mut s = String::new();
    writeln!(
        s,
        "#[repr(C, align(16))]\nstruct Proc{index}DmaMemory([[u8; {bytes}]; {slots}]);\n\
         #[unsafe(link_section = \".shared\")]\n\
         static mut PROC{index}_DMA_MEMORY: Proc{index}DmaMemory =\n\
         Proc{index}DmaMemory([[0; {bytes}]; {slots}]);"
    )?;
    // SAFETY in the generated code: only the owning core's once-per-epoch
    // constructor can borrow this private, linker-aligned shared SRAM static.
    let field = Field::new(
        format!("pub dma_pool: ::rp1_hal::dma::Pool<{slots}>,\n"),
        format!(
            "dma_pool: unsafe {{ ::rp1_hal::dma::Pool::__from_declared(\n\
                &raw mut PROC{index}_DMA_MEMORY.0) }},\n"
        ),
        Step::Tokens,
    );
    Ok((s, Some(field)))
}

/// An instance's `ProcNResources` field and the pins its resource bundles.
struct InstanceResource {
    field: Field,
    pins: Vec<u8>,
}

/// The resource of one declared instance. Its type aliases go to `source`.
fn instance_resource(
    source: &mut String,
    core: &CoreContext<'_>,
    name: &str,
    instance: &metadata::Instance,
) -> Result<InstanceResource> {
    let index = core.index;
    let (ty, init, pins) = match instance {
        metadata::Instance::Dma(channels) => dma_resource(
            source,
            index,
            channels.selected(),
            core.c.instances.contains_key("pio"),
            core.dma_irq,
        )?,
        metadata::Instance::Pio(pio) => pio_resource(
            source,
            index,
            pio,
            core.managed
                .iter()
                .copied()
                .filter(|(irq, _)| irq.instance == name),
        )?,
        _ => peripheral_resource(
            source,
            name,
            instance,
            core.managed
                .iter()
                .find(|(irq, _)| irq.instance == name)
                .map(|(_, line)| (*line, index)),
        )?,
    };
    Ok(InstanceResource {
        field: Field::new(
            format!("pub {name}: {ty},\n"),
            format!("{name}: {init},\n"),
            Step::Tokens,
        ),
        pins,
    })
}

/// `ProcNPins` with the declared pins that no resource bundles, and its `pins` field.
fn pins(
    source: &mut String,
    core: &CoreContext<'_>,
    instances: &[InstanceResource],
    safety_pins: &[u8],
) -> Result<Field> {
    let CoreContext { index, c, .. } = *core;
    let pio_pins = c
        .instances
        .values()
        .find_map(|instance| match instance {
            metadata::Instance::Pio(pio) => Some(pio.pins.as_slice()),
            _ => None,
        })
        .unwrap_or_default();
    let pins: Vec<_> = c
        .pins()
        .into_iter()
        // The doorbell pin's force bit belongs to the doorbell, not to a `Pin`.
        .filter(|p| Some(*p) != c.doorbell)
        .filter(|p| !instances.iter().any(|instance| instance.pins.contains(p)))
        // The declared safety pins belong to `rp1::safety` (the owner's only).
        .filter(|p| !safety_pins.contains(p))
        .map(|pin| {
            if pio_pins.contains(&pin) {
                (pin, "pio::PioPin", "__new")
            } else {
                (pin, "gpio::Pin", "new")
            }
        })
        .collect();
    source.push_str(&format!("pub struct Proc{index}Pins {{\n_private: ::core::marker::PhantomData<::core::cell::Cell<()>>,\n"));
    let mut init = format!("pins: Proc{index}Pins {{\n_private: ::core::marker::PhantomData,\n");
    for (pin, ty, constructor) in &pins {
        writeln!(source, "pub gpio{pin}: ::rp1_hal::{ty}<{pin}>,")?;
        writeln!(
            init,
            "gpio{pin}: unsafe {{ ::rp1_hal::{ty}::{constructor}() }},"
        )?;
    }
    source.push_str("}\n");
    init.push_str("},\n");
    Ok(Field::new(
        format!("pub pins: Proc{index}Pins, "),
        init,
        Step::Bindings,
    ))
}

/// The IRQ lines this core declares and rp1-hal does not manage: they become `ProcNIrq` fields.
fn irq_lines(core: &CoreContext<'_>) -> Vec<&'static board::VerifiedIrq> {
    let c = core.c;
    board::irq_routes_for(core.index)
        .filter(|line| line.irq != board::DMA_IRQ)
        .filter(|line| {
            !core
                .managed
                .iter()
                .any(|(_, managed_line)| managed_line.name == line.name)
        })
        .filter(|line| match line.owner {
            board::IrqOwner::GpioBank0 => {
                !c.gpio_irq.is_empty() || c.doorbell.is_some() || core.startup_pin.is_some()
            }
            board::IrqOwner::Alarm(alarm) => c
                .timer
                .iter()
                .copied()
                .chain(c.periodic_alarm())
                .any(|declared| declared.number() == alarm),
            // By block, not name: the ADC's line is ADC_FIFO.
            board::IrqOwner::Instance(_) => c.instances.keys().any(|key| {
                metadata::peripheral_id(&key.to_ascii_uppercase()).ok()
                    == Some(line.owner.ownership())
            }),
        })
        .collect()
}

/// `__irq_procN`: which vectors `#[interrupt(procN)]` admits, with the error that names the
/// missing declaration.
fn irq_admission_module(
    core: &CoreContext<'_>,
    lines: &[&'static board::VerifiedIrq],
) -> Result<String> {
    let mut s = String::new();
    let index = core.index;
    let undeclared = format!(
        "{{Self}} is not declared for proc{index}. Add a supported source to [package.metadata.rp1.proc{index}]"
    );
    let bank0_error = if core.generates_bank0_handler {
        "IO_BANK0 has no application sources. Declare gpio_irq or set custom_doorbell_handler = true"
    } else {
        &undeclared
    };
    writeln!(
        s,
        "#[doc(hidden)]\n#[allow(non_camel_case_types)]\npub mod __irq_proc{index} {{\n\
         pub trait Handler {{}}\n\
         mod sealed {{ pub trait Admitted {{}} }}\n\
         #[diagnostic::on_unimplemented(message = {undeclared:?})]\n\
         pub trait Declared: sealed::Admitted {{}}\n\
         impl<T: sealed::Admitted> Declared for T {{}}\n\
         #[diagnostic::on_unimplemented(message = {bank0_error:?})]\n\
         pub trait Bank0Declared: sealed::Admitted {{}}\n\
         impl<T: sealed::Admitted> Bank0Declared for T {{}}"
    )?;
    for name in rp1_pac::INTERRUPT_NAMES {
        writeln!(s, "pub enum {name} {{}}")?;
    }
    // The core's SysTick exception, admitted by `systick = true`.
    s.push_str("pub enum SysTick {}\n");
    if core.c.systick {
        s.push_str("impl sealed::Admitted for SysTick {}\n");
    }
    for line in lines {
        if !core.generates_bank0_handler || line.irq != 0 || core.user_bank0 {
            writeln!(s, "impl sealed::Admitted for {} {{}}", line.name)?;
        }
    }
    s.push_str("}\n");
    Ok(s)
}

/// `procN_irq`: the binding type of each declared line.
fn irq_bindings_module(
    core: &CoreContext<'_>,
    lines: &[&'static board::VerifiedIrq],
) -> Result<String> {
    let mut s = String::new();
    let index = core.index;
    writeln!(
        s,
        "/// Binding types for IRQ resources declared by proc{index}.\n\
         #[allow(non_camel_case_types)]\npub mod proc{index}_irq {{"
    )?;
    for line in lines {
        let board::VerifiedIrq {
            name, irq, owner, ..
        } = line;
        let source = owner.source_type();
        let priority = match (core.generates_bank0_handler && *irq == 0, core.user_bank0) {
            (true, true) => ", ::rp1_rt::interrupt::SharedDoorbell",
            (true, false) => ", ::rp1_rt::interrupt::FixedDoorbell",
            (false, _) => "",
        };
        writeln!(
            s,
            "pub type {name} = ::rp1_rt::interrupt::Binding<::rp1_rt::interrupt::{source}, {irq}, {index}{priority}>;"
        )?;
    }
    s.push_str("}\n");
    Ok(s)
}

/// `ProcNIrq` with a binding per declared line and a `PinIrq` per `gpio_irq` pin, and its
/// `irq` field.
fn irq(
    source: &mut String,
    core: &CoreContext<'_>,
    lines: &[&'static board::VerifiedIrq],
) -> Result<Field> {
    let index = core.index;
    writeln!(
        source,
        "#[allow(non_snake_case)]\npub struct Proc{index}Irq {{\n_private: ::core::marker::PhantomData<::core::cell::Cell<()>>,"
    )?;
    let mut init = format!("irq: Proc{index}Irq {{\n_private: ::core::marker::PhantomData,\n");
    for line in lines {
        let name = line.name;
        writeln!(source, "pub {name}: proc{index}_irq::{name},")?;
        writeln!(
            init,
            "{name}: unsafe {{ ::rp1_rt::interrupt::Binding::new() }},"
        )?;
    }
    for pin in &core.c.gpio_irq {
        writeln!(
            source,
            "pub gpio{pin}: ::rp1_hal::gpio::PinIrq<{pin}, {index}>,"
        )?;
        writeln!(
            init,
            "gpio{pin}: unsafe {{ ::rp1_hal::gpio::PinIrq::new() }},"
        )?;
    }
    source.push_str("}\n");
    init.push_str("},\n");
    Ok(Field::new(
        format!("pub irq: Proc{index}Irq,\n"),
        init,
        Step::Bindings,
    ))
}

/// The declared alarms (`TIMER_ALARMn`), the wait timer, the periodic alarm and SysTick.
fn timers(core: &CoreContext<'_>) -> Result<Vec<Field>> {
    let CoreContext { index, c, .. } = *core;
    let mut fields = Vec::new();
    for alarm in &c.timer {
        let ty = alarm.hal_type();
        fields.push(Field::new(
            format!("pub TIMER_{alarm}: {ty},\n"),
            format!("TIMER_{alarm}: unsafe {{ <{ty}>::new() }},\n"),
            Step::Bindings,
        ));
    }
    if let Some(alarm) = core.wait_alarm {
        let decl = "pub wait_timer: ::rp1_hal::timer::WaitTimer,\n";
        fields.push(if core.scmi_start {
            // Bound before the struct, see `resources_struct`.
            Field::new(decl, "wait_timer,\n", Step::AfterScmiServer)
        } else {
            Field::new(
                decl,
                format!("wait_timer: {},\n", core.bind_wait_timer(alarm)?),
                Step::WaitTimer,
            )
        });
    }
    if let Some(alarm) = c.periodic_alarm() {
        let ty = alarm.hal_type();
        fields.push(Field::new(
            format!("pub periodic: {ty},\n"),
            format!("periodic: unsafe {{ <{ty}>::new() }},\n"),
            Step::Bindings,
        ));
    }
    if c.systick {
        fields.push(Field::new(
            format!("pub systick: ::rp1_hal::systick::SysTick<{index}>,\n"),
            "systick: unsafe { ::rp1_hal::systick::SysTick::__new() },\n",
            Step::Bindings,
        ));
    }
    Ok(fields)
}

/// The host interrupt, the doorbell, the link, proc1's SCMI server, and proc0's proc1
/// launcher and platform token.
fn link_and_platform(core: &CoreContext<'_>) -> Vec<Field> {
    let CoreContext { d, index, c, .. } = *core;
    let mut fields = Vec::new();
    if c.host_irq {
        fields.push(Field::new(
            "pub host_irq: ::rp1_link::notify::VectorOwner,\n",
            "host_irq: unsafe { ::rp1_link::notify::VectorOwner::__new() },\n",
            Step::Tokens,
        ));
    }
    if c.doorbell.is_some() {
        fields.push(Field::new(
            format!("pub doorbell: Doorbell{index},\n"),
            format!("doorbell: unsafe {{ Doorbell{index}::new() }},\n"),
            Step::Tokens,
        ));
    }
    if core.has_link {
        fields.push(Field::new(
            format!("pub link: link::Proc{index}LinkInit,\n"),
            format!("link: link::Proc{index}LinkInit::new(),\n"),
            Step::Tokens,
        ));
    }
    if core.scmi_start {
        fields.push(Field::new(
            "/// The SCMI server on proc1's IO_BANK1 line, started before `main` (`services.scmi`); \
             `Err` when it does not serve.\n\
             pub scmi: ::core::result::Result<::rp1_hal::scmi::Scmi<::rp1_rt::Proc1>, ::rp1_hal::platform::ScmiNotReady>,\n",
            format!(
                "scmi: unsafe {{ ::rp1_hal::scmi::Scmi::<::rp1_rt::Proc1>::__start({}, &mut wait_timer) }},\n",
                scmi_priority(d)
            ),
            Step::ScmiServer,
        ));
    }
    if index == 0 {
        fields.push(Field::new(
            "pub proc1: ::rp1_rt::Proc1Launcher,\n",
            "proc1: unsafe { ::rp1_rt::Proc1Launcher::new() },\n",
            Step::Tokens,
        ));
        let [r0, r1, r2] = d.linux_resets();
        // The only clk_sys rate v0.1 accepts, also when the declaration leaves it out.
        let sys_hz = d.clock.clk_sys_hz.unwrap_or(200_000_000);
        fields.push(Field::new(
            format!(
                "pub platform: ::rp1_hal::platform::Token<::rp1_rt::Proc{}>,\n",
                d.scmi_core()
            ),
            format!(
                "platform: unsafe {{ ::rp1_hal::platform::Token::new(::rp1_hal::linux_blocks::LinuxBlocks::new([{r0:#x}, {r1:#x}, {r2:#x}]), {sys_hz}, {}) }},\n",
                scmi_priority(d)
            ),
            Step::Tokens,
        ));
    }
    fields
}

/// `ProcNResources` and its `new()`, which also runs the core's startup doorbell steps.
fn resources_struct(
    core: &CoreContext<'_>,
    wake: Option<rp1_proto::note::LinkWake>,
    mut fields: Vec<Field>,
) -> Result<String> {
    let index = core.index;
    let ty = format!("Proc{index}Resources");
    let mut s = format!("#[allow(non_snake_case)]\n#[non_exhaustive]\npub struct {ty} {{ ");
    for field in &fields {
        s.push_str(&field.decl);
    }
    let resource_init = if core.owner_kick {
        "let mut resources = Self"
    } else if core.startup_pin.is_some() && index == 0 {
        "let resources = Self"
    } else {
        "Self"
    };
    // proc1's SCMI start bounds its waits with proc1's wait timer, before `main` has it.
    let early_wait_timer = match core.wait_alarm {
        Some(alarm) if core.scmi_start => {
            format!("let mut wait_timer = {};\n", core.bind_wait_timer(alarm)?)
        }
        _ => String::new(),
    };
    write!(
        s,
        "_core: ::core::marker::PhantomData<::rp1_rt::Proc{index}>,\n}}\nimpl {ty} {{\n\
         /// # Safety\n/// Runtime only, once on the owning core.\n\
         pub(crate) unsafe fn new(_core: &::rp1_rt::Proc{index}) -> Self {{ {early_wait_timer}{resource_init} {{ \
         _core: ::core::marker::PhantomData, "
    )?;
    fields.sort_by_key(|field| field.step);
    for field in &fields {
        s.push_str(&field.init);
    }
    if core.startup_pin.is_some() {
        s.push_str("};\n");
        if let Some(config) = wake.filter(|_| index == 0) {
            writeln!(
                s,
                "unsafe {{ ::rp1_link::generated::startup_advertise({}) }};",
                config.offered_caps
            )?;
        }
        if core.owner_kick {
            s.push_str("resources.irq.IO_BANK0.enable();\nunsafe { ::rp1_link::notify::__startup_owner_enter() };\n");
        }
        s.push_str("resources } }\n");
    } else {
        s.push_str("} } }\n");
    }
    Ok(s)
}

/// `rp1::platform`: `prepare`.
fn platform_module(d: &metadata::Declaration) -> String {
    // Step 3 of the platform's prepare is the declared log, if there is one.
    let log = if d.log.is_some() {
        "super::log::init"
    } else {
        "|_| Ok(())"
    };
    let core = format!("::rp1_rt::Proc{}", d.scmi_core());
    let (error, start) = if d.scmi_core() == 1 {
        (
            "::rp1_hal::platform::InitError<::rp1_hal::platform::ScmiNotReady>",
            "`start(launched, &mut p.wait_timer)` on the result waits for proc1's SCMI server and brings up the relay and the link",
        )
    } else {
        (
            "::rp1_hal::platform::InitError",
            "`start` on the result brings up the SCMI server and the link",
        )
    };
    format!(
        "pub mod platform {{\n\
         /// Clocks, the blocks Linux owns, the log and a quiesced PCIe endpoint (`rp1_hal::platform`). \
         proc0, once, before any driver; {start}.\n\
         pub fn prepare(core: &mut ::rp1_rt::Proc0, token: ::rp1_hal::platform::Token<{core}>) \
         -> ::core::result::Result<::rp1_hal::platform::Prepared<{core}>, {error}> {{ \
         token.prepare(core, {log}) }}\n}}\n"
    )
}

/// rp1-rt's hook for a core's end (`__rp1_log_end`), empty without `[log]`. rp1-rt calls it
/// with the calling core, only where neither that context nor what it interrupted continues
/// (`Logger::end_of_core`'s contract).
const NO_LOG: &str = "#[doc(hidden)] #[unsafe(no_mangle)] unsafe fn __rp1_log_end(_core: u32) {}\n";

/// `rp1::log`: the declared UART0 logger, and rp1-rt's hook that gives up an ended core's
/// claim on it; only the empty hook without `[log]`.
fn log_module(d: &metadata::Declaration) -> String {
    let Some(log) = &d.log else {
        return NO_LOG.to_string();
    };
    format!(
        "pub mod log {{\n\
         #[doc(hidden)] #[unsafe(no_mangle)] #[inline(never)] \
         unsafe fn __rp1_log_end(core: u32) {{ unsafe {{ LOGGER.end_of_core(core) }} }}\n\
         #[unsafe(link_section=\".shared\")] static LOGGER: ::rp1_hal::logging::Logger = \
         unsafe {{ ::rp1_hal::logging::Logger::new() }};\n\
         pub fn init(core: &mut ::rp1_rt::Proc0) -> Result<(),::rp1_hal::Error> {{ \
         LOGGER.init(core,::rp1_hal::fugit::HertzU32::from_raw({})) }}\n\
         pub fn write(args: ::core::fmt::Arguments<'_>) -> ::core::fmt::Result {{ LOGGER.write(args) }}\n\
         pub fn dropped() -> u32 {{ ::rp1_hal::logging::dropped() }}\n}}\n",
        log.baudrate
    )
}

fn pio_resource(
    source: &mut String,
    core: usize,
    pio: &metadata::PioSelection,
    lines: impl Iterator<Item = (&'static driver_irq::DriverIrq, &'static board::VerifiedIrq)>,
) -> Result<(String, String, Vec<u8>)> {
    let mut bindings = String::new();
    let mut routes = 0u8;
    for (driver, line) in lines {
        let number = driver.number(line)?;
        routes |= 1 << number;
        let irq = line.irq;
        let owner = line.owner.source_type();
        write!(
            bindings,
            "::rp1_hal::pio::__bind_irq::<{number}, {irq}, {core}>(::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{owner}, {irq}, {core}>::new());"
        )?;
    }
    let capability = if routes == 0 {
        String::new()
    } else {
        format!(", ::rp1_hal::pio::Irq<{core}, {routes}>")
    };
    let mask = pio.sms.iter().fold(0u8, |mask, &sm| mask | (1 << sm));
    writeln!(
        source,
        "/// The declared state machines.\n#[non_exhaustive] pub struct PioStateMachines {{ _private: (),"
    )?;
    let mut sms = String::new();
    for &sm in &pio.sms {
        writeln!(
            source,
            "pub sm{sm}: ::rp1_hal::pio::UninitStateMachine<{sm}{capability}>,"
        )?;
        write!(sms, "sm{sm}: ::rp1_hal::pio::UninitStateMachine::__new(),")?;
    }
    writeln!(
        source,
        "}}\n/// Exclusive ownership of both PIO windows.\n\
         pub type PioParts = ::rp1_hal::pio::PioParts<{mask}, PioStateMachines>;"
    )?;
    // Pins remain unconfigured in ProcNPins until the application selects their roles.
    Ok((
        "PioParts".into(),
        format!(
            "unsafe {{ {bindings}PioParts::__new(PioStateMachines {{ _private: (), {sms} }}) }}"
        ),
        Vec::new(),
    ))
}

/// Field type, initializer and bundled pins of a peripheral instance's resource.
/// UART, SPI and I²C also emit aliases for the required pin tuple and driver in `rp1`.
/// Managed ADC emits an alias for its pinless parts and initialized driver.
/// UART CTS/RTS stay in `pins` (rp1-hal has no flow control).
fn peripheral_resource(
    source: &mut String,
    name: &str,
    instance: &metadata::Instance,
    managed: Option<(&board::VerifiedIrq, usize)>,
) -> Result<(String, String, Vec<u8>)> {
    use metadata::Instance;
    let n = board::find_instance(name)
        .ok_or_else(|| format!("unknown instance {name}"))?
        .number;
    let (module, driver, signals) = match instance {
        Instance::Uart(p) => ("uart", "Uart", [("tx", p.tx), ("rx", p.rx)].to_vec()),
        Instance::I2c(p) => ("i2c", "I2c", [("sda", p.sda), ("scl", p.scl)].to_vec()),
        Instance::Spi(p) => (
            "spi",
            "Spi",
            [("sck", p.sck), ("mosi", p.mosi), ("miso", p.miso)].to_vec(),
        ),
        // PWM outputs are optional: keep the declared pins in ProcNPins, with a block token.
        Instance::Pwm(_) => {
            let Some((line, core)) = managed else {
                let ty = format!("::rp1_hal::pwm::Token<{n}>");
                return Ok((
                    ty.clone(),
                    format!("unsafe {{ <{ty}>::new() }}"),
                    Vec::new(),
                ));
            };
            let ty = format!("::rp1_hal::pwm::Token<{n}, ::rp1_hal::pwm::Irq<{core}>>");
            let irq = line.irq;
            let owner = line.owner.source_type();
            let init = format!(
                "unsafe {{ <{ty}>::__new(::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{owner}, {irq}, {core}>::new()) }}"
            );
            return Ok((ty, init, Vec::new()));
        }
        Instance::Dma(_) => unreachable!("DMA has a declaration-specific channel set"),
        Instance::Pio(_) => unreachable!("PIO has a declaration-specific SM set"),
        Instance::Adc {} => {
            let Some((line, core)) = managed else {
                let ty = "::rp1_hal::adc::Token";
                return Ok((ty.into(), format!("unsafe {{ {ty}::new() }}"), Vec::new()));
            };
            let module = "::rp1_hal::adc";
            let capability = format!("{module}::Irq<{n}, {core}>");
            writeln!(
                source,
                "/// Declared ADC parts including its FIFO interrupt capability.\npub type AdcParts = {module}::Parts<{capability}>;\n\
                 /// Initialized driver for the declared ADC.\npub type Adc = {module}::Adc<{capability}>;"
            )?;
            let irq = line.irq;
            let source_type = line.owner.source_type();
            let init = format!(
                "unsafe {{ AdcParts::__new(::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{source_type}, {irq}, {core}>::new()) }}"
            );
            return Ok(("AdcParts".into(), init, Vec::new()));
        }
    };
    let pins = signals
        .iter()
        .map(|(role, pin)| pin.ok_or_else(|| format!("{name}.{role} is missing").into()))
        .collect::<Result<Vec<u8>>>()?;
    let pin_types = pins
        .iter()
        .map(|pin| format!("::rp1_hal::gpio::Pin<{pin}>"))
        .collect::<Vec<_>>();
    let alias = format!("{driver}{n}");
    let required = format!("{alias}Pins");
    let capability = managed
        .map(|(_, core)| format!(", ::rp1_hal::{module}::Irq<{n}, {core}>"))
        .unwrap_or_default();
    let role = match (instance, managed) {
        (Instance::I2c(_) | Instance::Spi(_), Some(_)) => {
            format!(", ::rp1_hal::{module}::Controller")
        }
        _ => String::new(),
    };
    writeln!(
        source,
        "/// Required pin routes for the declared `{name}`.\n\
         pub type {required} = ({});\n\
         /// Initialized driver for the declared `{name}`.\n\
         pub type {alias} = ::rp1_hal::{module}::{driver}<{n}, {required}{role}{capability}>;",
        pin_types.join(", "),
    )?;
    let parts = format!("::rp1_hal::{module}::Parts<{n}, {required}{capability}>");
    let token = format!("::rp1_hal::{module}::Token::new()");
    let mut builder = format!("::rp1_hal::{module}::Pins::<{n}>::builder()");
    for (role, _) in &signals {
        // The managed resource constructor wraps the whole builder in its unsafe block.
        if managed.is_some() {
            write!(builder, ".{role}(::rp1_hal::gpio::Pin::new())")?;
        } else {
            write!(builder, ".{role}(unsafe {{ ::rp1_hal::gpio::Pin::new() }})")?;
        }
    }
    let (ty, init) = if let Some((line, core)) = managed {
        let ty = format!("{alias}Parts");
        writeln!(
            source,
            "/// Declared parts including the driver's IRQ capability.\npub type {ty} = {parts};"
        )?;
        let irq = line.irq;
        let source_type = line.owner.source_type();
        let init = format!(
            "unsafe {{ {ty}::__new({token}, {builder}, ::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{source_type}, {irq}, {core}>::new()) }}"
        );
        (ty, init)
    } else {
        let init = format!("::rp1_hal::{module}::Parts::new(unsafe {{ {token} }}, {builder})");
        (parts, init)
    };
    Ok((ty, init, pins))
}

fn dma_resource(
    source: &mut String,
    core: usize,
    channels: &[u8],
    pio: bool,
    irq: bool,
) -> Result<(String, String, Vec<u8>)> {
    let ty = format!("Proc{core}Dma");
    let mode = if irq { "Irq" } else { "Polled" };
    let gate = if pio {
        ", ::rp1_hal::dma::PioRequests"
    } else {
        ""
    };
    let mode_init = if irq {
        let line = board::DMA_IRQ;
        let owner = board::IrqOwner::Instance(rp1_proto::BlockId::Dma).source_type();
        format!(
            "::rp1_hal::dma::Irq::__bind(\
            ::rp1_rt::interrupt::Binding::<::rp1_rt::interrupt::{owner}, {line}, {core}>::new())"
        )
    } else {
        "::rp1_hal::dma::Polled::__new()".into()
    };
    let initialized = format!("{ty}Channels");
    writeln!(
        source,
        "/// Completion and request capabilities for the DMA owner on proc{core}.\n\
         pub type DmaMode = ::rp1_hal::dma::{mode}<{core}{gate}>;\n\
         /// DMA channel owned by proc{core}.\n\
         pub type DmaChannel<const N: u8> = ::rp1_hal::dma::Channel<N, DmaMode>;\n\
         /// Initialized channels issued by the proc{core} DMA declaration.\n\
         #[non_exhaustive]\npub struct {initialized} {{"
    )?;
    for n in channels {
        writeln!(source, "pub ch{n}: DmaChannel<{n}>,")?;
    }
    writeln!(
        source,
        "_controller: ::rp1_hal::dma::Dma<DmaMode>,\n}}\n\
         /// Controller owned by `proc{core}.dma`.\n\
         pub struct {ty}(::rp1_hal::dma::Token<DmaMode>);"
    )?;
    writeln!(
        source,
        "impl {ty} {{\n\
            pub fn init(self, clocks: &::rp1_hal::clocks::Clocks) -> ::core::result::Result<\
                {initialized}, ::rp1_hal::InitError<Self, ::rp1_hal::dma::Error>> {{\n\
                #[allow(unused_mut)]\n\
                let mut controller = self.0.init(clocks).map_err(|e| e.map_parts(Self))?;\n\
                Ok({initialized} {{"
    )?;
    for n in channels {
        writeln!(source, "ch{n}: unsafe {{ controller.channel() }},")?;
    }
    writeln!(
        source,
        "_controller: controller,\n}})\n}}\n}}\n\
         impl {initialized} {{\n\
             /// Request graceful disable on every issued channel, then check all eight slots.\n\
             pub fn try_stop_all(&mut self) -> Result<(), ::rp1_hal::dma::Error> {{\n\
                 let result = Ok(());"
    )?;
    for n in channels {
        // Evaluate every recovery even if an earlier channel is still draining.
        writeln!(source, "let result = result.and(self.ch{n}.try_recover());")?;
    }
    writeln!(
        source,
        "        result.and_then(|()| self._controller.__check_idle())\n}}\n\
             /// Request stops, then recheck by timer IRQ until the earlier of end and 999 µs after entry.\n\
             pub fn stop_all_until(&mut self, wait: &mut ::rp1_hal::timer::WaitTimer,\n\
                 end: ::rp1_hal::timer::Deadline) -> Result<(), ::rp1_hal::dma::Error> {{\n\
                 ::rp1_hal::dma::__stop_until(wait, end, || self.try_stop_all())\n}}\n\
             /// Return the declaration's token after all channels prove idle.\n\
             pub fn try_free(mut self) -> Result<{ty}, ::rp1_hal::FreeError<Self, ::rp1_hal::dma::Error>> {{\n\
                 if let Err(error) = self.try_stop_all() {{\n\
                     return Err(::rp1_hal::FreeError::new(self, error));\n\
                 }}\n\
                 // SAFETY: this set owns all issued channels and just proved them idle.\n\
                 match unsafe {{ self._controller.__try_free() }} {{\n\
                     Ok(token) => Ok({ty}(token)),\n\
                     Err(e) => {{\n\
                         let (controller, error) = e.into_parts();\n\
                         Err(::rp1_hal::FreeError::new(Self {{ _controller: controller, ..self }}, error))\n\
                     }},\n\
                 }}\n}}\n\
             /// Wait in thread mode for a bounded stop before returning the token.\n\
             pub fn free_until(mut self, wait: &mut ::rp1_hal::timer::WaitTimer,\n\
                 end: ::rp1_hal::timer::Deadline) -> Result<{ty}, ::rp1_hal::FreeError<Self, ::rp1_hal::dma::Error>> {{\n\
                 match self.stop_all_until(wait, end) {{\n\
                     Ok(()) => self.try_free(),\n\
                     Err(error) => Err(::rp1_hal::FreeError::new(self, error)),\n\
                 }}\n}}\n}}"
    )?;
    let init = format!("{ty}(unsafe {{ ::rp1_hal::dma::Token::new({mode_init}) }})");
    Ok((ty, init, Vec::new()))
}
