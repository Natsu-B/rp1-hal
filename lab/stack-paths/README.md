# Platform stack and size checks (`stack-paths`, `plat-verify`, STATIC)

The platform handlers run on proc0's MSP on top of the user's code. With `T` the thread's
own use, `H_p` the bound of each user handler priority `p`, and `F = 36` B per exception
frame (32 B of state + 4 B alignment, no FPU), proc0's deepest chain is a configurable fault
(priority 1) on IRQ57's frame, IRQ53 (priority 0) preempting the fault handler and a HardFault
on top:

```text
need0  = T + Σ H_p + H57 + Hfault + H53 + Hhard + (|U| + 4) · F
S_plat = H57 + Hfault + H53 + Hhard + 4 · F              (the platform's share)
stack0 = user + PLATFORM_STACK_MARGIN                  (user: declared, default 2 KiB)
```

`Hfault` is the deepest of the MemManage, BusFault and UsageFault handlers, which share
rp1-rt's configurable fault stub. A priority-1 fault can preempt normal priority-6 IRQ57.
IRQ53 can preempt that fault before it masks interrupts, and HardFault can preempt IRQ53.
`Hhard` is the bound of rp1-rt's HardFault path. An NMI handler other than the default one would add
`Hnmi + F` on top; the platform enables no NMI source (HYP), so the default handler in the NMI
slot is not counted. The platform bounds only `S_plat`; the user part `T + Σ H_p` has no bound
here. rp1-build's `PLATFORM_STACK_MARGIN` (768 B) covers the largest `S_plat` in the table
below (568 B, STATIC 2026-12-02; 200 B left). rp1-build adds it to proc0's user stack,
declared or default, and gives it to the linker as `__stack_margin0`: proc0's default stack is
2816 B, and `stack = { proc0 = "1KiB" }` gives 1792 B.

## Static bound (`stack-paths`)

`stack-paths` is a host tool. It disassembles a firmware ELF with `arm-none-eabi-objdump`
(`RP1_OBJDUMP` overrides it) and bounds the stack use of the proc0 platform roots, which it
takes from the vector table: IRQ57, IRQ53, HardFault, MemManage, BusFault, UsageFault and NMI.
It also checks both cores' fault vectors and reset paths (P2e/P5). A passing check verifies
that the fault stub restores its saved EXC_RETURN and entry SP after the ordinary Rust call,
and that startup sets CCR.STKALIGN before enabling the faults and clearing PRIMASK.
It reads proc0's stack and its
platform margin from the ELF (`__stack_size0`, `__stack_margin0`), prints `S_plat` and fails
when `S_plat` exceeds the margin, or the margin leaves no user stack (`reason=proc0-stack`). An
ELF without `__stack_margin0` (built before rp1-build had it) is an error (exit status 2):

```sh
cargo rp1 build -p irq-proof --target thumbv7m-none-eabi --release
cargo run -p stack-paths -- target/thumbv7m-none-eabi/release/irq-proof
# stack_fault_setup=PASS
# stack root=<symbol> vector=<slot> bytes=N   (one line per root)
# stack_static=PASS s_plat=N h57=N h53=N hhard=N hfault=N hnmi=none margin=768 stack0=2816
# stack_static=FAIL reason=<code> at=<symbol+offset> root=<symbol>        (exit status 1)
# stack_static=FAIL reason=margin|proc0-stack s_plat=N ... stack0=N        (exit status 1)
# stack_services scmi=proc0|proc1                                          (the NOTE's SERVICES)
# stack_static1=PASS s_plat=N hscmi=N hhard=N hfault=N hnmi=none margin=768 stack1=2816
```

When the NOTE's SERVICES record names proc1 as the SCMI serving core, proc1 runs the server on
its own MSP and `stack-paths` bounds it too: `S_plat1 = Hscmi + Hfault + Hhard + 3 · F`
(a configurable fault on the server's frame, a HardFault on top) against `__stack_margin1`.
A missing or zero `__stack_margin1` is then `stack_static1=FAIL reason=no-margin1`.
`check-stack-bound.py` requires `stack_static1=PASS` within 768 B exactly when the services
line names proc1; CI runs it on every budgeted image and on `scmi-relay`.

The rules and the conservative choices (tail calls, noreturn calls, jump tables, linker
thunks) are documented in `stack-paths/src/lib.rs`. Anything the tool cannot bound is a FAIL:
an SP write other than push/pop, `sub|add sp, #imm` or immediate SP-indexed writeback,
recursion, or an unresolved indirect call or jump. `--root <symbol>` adds a root and
`--cut <symbol>` treats calls to a function as 0 bytes and noreturn. A cut run prints
`stack_static=DIAG` and exits non-zero: it is a diagnostic, never a PASS.

A panic in an interrupt handler runs on that handler's stack, so the panic path is part of
the bound. The default rp1-rt handler records `Panicked` in the link page if the core was
running, sets BASEPRI to `0x40`, clears PRIMASK and waits in a `wfi` loop (STATIC / unverified on hardware).
Both shm-firmware profiles, irq-proof, irq-sweep, pwm-loopback and scmi-starvation use this
handler. irq-proof selects `default-panic-handler` explicitly alongside its timed critical section.

irq-sweep, pwm-loopback and scmi-starvation report panics through the link page.
The sweep verifier also rejects `IRQ_SWEEP_PANIC` in legacy captures. Stage the
[matching Linux status client](../realos/README.md#linux-status-client) before the final check. For PWM,
run `check-core-status.sh pwm "$NONCE"` after `PWM_DONE`, using `PWM_BOOT`'s
nonce. For SCMI starvation, run `check-core-status.sh scmi "$NONCE"` after
`SCMI_STARVE_END`, using `SCMI_STARVE_READY`'s nonce. Require
`LAB_FINAL_END` with `result=PASS` and both cores `Running` in the captured
Linux output. These checks are STATIC until the next hardware run.

STATIC (2026-12-02, release builds, rustc 1.99.1, bytes):

| Firmware | `stack_static` | H57 | H53 | Hhard | Hfault | Hnmi | `S_plat` |
|---|---|---:|---:|---:|---:|---:|---:|
| examples/dual-core | PASS | 320 | 24 | 24 | 56 | none | 568 |
| examples/peripherals | PASS | 160 | 8 | 24 | 56 | none | 392 |
| servo-skeleton (default, `outputs`) | PASS | 160 | 24 | 24 | 56 | none | 408 |
| ping-firmware (`link-wake`) | PASS | 320 | 24 | 24 | 56 | none | 568 |
| irq-proof | PASS | 160 | 24 | 24 | 56 | none | 408 |
| irq-sweep | PASS | 160 | 8 | 24 | 56 | none | 392 |
| pwm-loopback | PASS | 160 | 8 | 24 | 56 | none | 392 |
| scmi-starvation | PASS | 160 | 8 | 24 | 56 | none | 392 |
| shm-firmware (default) | PASS | 160 | 24 | 24 | 56 | none | 408 |
| dma-irq-parity (profile `dma-irq-lab`) | FAIL `sp-above-entry` | - | - | - | - | - | unknown |

dma-irq-parity is built for size: the compiler outlines function epilogues, which the tool does
not follow. The DMA gate checks interrupt nesting separately with
`dma-irq-parity/stack_bound.py` (STATIC, `dma-irq-lab` transfer and recovery images).
The linked SCMI IRQ57 path uses 208 B before its exception frame.

| DMA owner | Nesting bound, owner / peer (B) | Minimum UART-reported unused stack, owner / peer (B) |
|---|---:|---:|
| proc0 | 708 / 324 | 1020 / 324 |
| proc1 | 388 / 644 | 396 / 964 |

Each run must leave at least the larger of the current nesting bound and the bound of earlier
builds of this fixture (`EARLIER_NESTING` in `dma-irq-parity/verify.py`; the last column),
so a build that links a smaller handler does not lower the UART gate.

CI requires a bound of at most 768 B of every image with a size budget:

```sh
python3 lab/check-stack-bound.py target/thumbv7m-none-eabi/release/dual-core
# stack bound dual-core proc0 PASS s_plat=568/768 (200 left)
```

Host tests: `python3 lab/test_check_stack_bound.py`.

Each bounded image has `stack0=2816` and `margin=768`. Removing panic-time formatting resolved the
`core::fmt::write` indirect-call failures in irq-sweep, pwm-loopback and scmi-starvation.

## Verdict (`plat-verify.py`)

`plat-verify.py` takes the ELF and the UART captures of one boot of that ELF, records their
sha256, runs `stack-paths --size` (through `cargo run` in this repository, or `--stack-paths
EXE` / `STACK_PATHS`), records which stack-paths ran (the executable's sha256, or the
repository's commit and a dirty flag) and prints one row each, PASS, FAIL or INCOMPLETE:

```sh
python3 lab/plat-verify.py --elf target/thumbv7m-none-eabi/release/irq-proof \
    --uart0 UART0_LOG --uart10 UART10_LOG
# stack_static=PASS s_plat=580 ...       static bound (stack-paths)
# stack_watermark_free=PASS p0_min=N p1_min=N n=N need=512 stack0=N   observed, separate row
# size=PASS image=N/49152 ...            every budget has room left
# plat_verify=PASS|FAIL|INCOMPLETE
```

`stack_watermark_free` is the smallest untouched stack space the firmware reported after its
load, per core: proc0 from `IRQ_STACK p0_free= p0_size=`, proc1 from `p1_free=` and
`p1 shm cmd= ... stack_free=` (irq-proof). It is an
observation, not a bound or an overflow guard. The row is about proc0's headroom with the
platform handlers on top, so it needs a proc0 value and its size. Proc1 lines alone are INCOMPLETE.
A `p0_size=` or `p1_size=` that differs from the ELF's `stack0`
or `stack1` is FAIL `reason=other-image`: the capture is of another build. Give the capture of
one boot only. A row without evidence (no ELF, no capture, no line, the tool did not run) is
INCOMPLETE, never PASS. Exit status 0 = PASS, 1 = FAIL, 3 = INCOMPLETE. Host tests:
`python3 lab/test_plat_verify.py`. Unverified on hardware: no boot of these images has been checked with
`plat-verify` yet.

## Platform size (`stack-paths --size`, STATIC)

`--size` first prints what the platform costs in the image. It is host-side only: the ELF
holds everything (no UART line; the firmware does not report its own size).

```sh
cargo run -p stack-paths -- <firmware.elf> --size
# size budget image=N/49152 sram_free=N isram=N/8192 isram_free=N dsram_static=N stack0=N stack1=N margin=768 dsram_free0=N dsram_free1=N
# size owner=platform|runtime|user|unattributed code=N data=N bss=N
```

`image` is the shared-SRAM image (`__image_end`, as `cargo rp1 build` reports it), `stack0`
includes the platform `margin` (both from the ELF), and `dsram_freeN = 8192 - dsram_static - stackN`. Owners
come from symbol names: platform = `rp1_rt`, `rp1_hal`, `rp1_link`, `rp1_proto`, `rp1_pac`, `__rp1_*`,
the vector tables, the reset code and the `rp1` module that rp1-build generates; runtime =
`core` and compiler-builtins; user = the firmware crate and other named symbols;
unattributed = anonymous constants, literal pools and padding. LTO inlines platform code into
user functions (for example `platform::Prepared::start` into `main`), so the platform figure is a lower
bound and the user figure an upper bound. The compiler's panic entry symbol is attributed to
user code by name, including when rp1-rt supplies the handler.

STATIC (2026-11-26, reference revision `9a41f28`, rustc 1.99.1, release `cargo rp1 build`; bytes):

| Firmware | Image / 49152 | SRAM free | ISRAM / 8192 | Platform code | Runtime code | User code | Unattributed | stack0 (margin) / stack1 | DSRAM free p0 / p1 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| examples/dual-core | 27128 | 22024 | 1164 | 11192 | 6202 | 6200 | 3262 | 2816 (768) / 2048 | 5256 / 6024 |
| irq-proof | 44728 | 4424 | 6512 | 15486 | 6246 | 18750 | 3702 | 2816 (768) / 2048 | 4872 / 5640 |
| irq-sweep | 27304 | 21848 | 344 | 7906 | 4746 | 10852 | 3592 | 2816 (768) / 2048 | 5288 / 6056 |
| pwm-loopback | 18352 | 30800 | 352 | 8022 | 2892 | 5620 | 1592 | 2816 (768) / 2048 | 5296 / 6064 |
| scmi-starvation | 16400 | 32752 | 608 | 7108 | 2706 | 4668 | 1704 | 2816 (768) / 2048 | 5280 / 6048 |
| shm-firmware (default) | 38688 | 10464 | 3744 | 13860 | 8942 | 12404 | 3212 | 2816 (768) / 6144 | 5280 / 1952 |

**STATIC · 2026-11-29.** With link-wake PR C rebased onto PIO DMA, the
`pio-sm-parity` image has 32 B of shared SRAM headroom.
