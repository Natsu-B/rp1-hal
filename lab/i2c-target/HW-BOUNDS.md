# I²C target hardware acceptance

Count exactly two cold boots of the same target ELF and boot bundle. Require
distinct Linux boot IDs, `power-on-reset 1`, a valid wire 4 layout 2 (516) firmware note, successful DT checks,
and both RP1 I²C blocks disabled in Linux's live DT. Run both idle and loaded
after Linux reaches multi-user. The loaded phase runs CPU load and consecutive
Linux SCMI clock queries. Require positive SCMI request deltas during the
loaded workload.

Use GPIO12/13 for I²C2 and GPIO22/23 for I²C3. The 1 kΩ links are in series.
Keep ESP32 GPIO4, GPIO25 and GPIO34 inputs. Require the existing ESP32 wiring
probe to be disarmed. Keep ESP32 I²C1 address 0x2d available for its regression.
No EEPROM, ESP32 flashing or drive-mode changes.

Run each direction at 100 kHz and 400 kHz in both polling and managed IRQ mode
on every phase of every boot. Fast-mode Plus is conditional on qualifying
the physical pull-ups and rise time at both ends. The fixture continuity
record establishes the series links and weak-pull behavior. It has no
qualified external pull-up or analog rise-time measurement for the loopback,
so 1 MHz is NOT RUN on this wiring. The ESP32 peer lives on a different bus.
The 400 kHz fixture programs 625 ns high and 1,875 ns low at 200 MHz clk_sys.
The HAL programs the controller and target hold fields.

Each direction, speed, wait mode and load row requires:

- 10,000 writes, 10,000 reads and 1,000 write/repeated-START/read transactions,
  with seeded lengths 1, 2, 7, 8, 9, 16 and 64. Compare all data and require
  correctly ordered START, optional RESTART, transfer and STOP events, with
  exactly one STOP per addressed transaction. Chunks of the same operation
  may produce consecutive transfer events.
- 100 controller address NACKs across absent unicast and disabled general
  call. Require zero target events. Run 100 quiet waits, each returning
  Timeout within its 2,000 µs deadline + 50 µs.
- 100 one-byte filler reads with a target ReadUnanswered and controller data
  0xff. Split between explicit empty writes and advancing the event stream.
- 100 general-call writes with acknowledgement enabled, a distinct GeneralCall
  event and zero errors.
- For IRQ rows, require observed RX_FULL entries for write traffic and
  RD_REQ entries for reads. Require each measured assertion-to-ISR upper
  bound in [0, 50] µs. The core driving the controller samples the target's
  raw source before each controller service call. When proc0 is the
  controller, a priority-2 TIMER_2 observer also samples I²C3's raw
  levels every 10 µs plus ISR and rearm time, including during SCMI
  preemption. The target ISR subtracts the latest low source timestamp
  from either sampler, with one timer tick of margin.
  This is a conservative bound and wide brackets fail. Retain the separate
  thread-only upper bounds per row, including for RD_REQ service.
- For all reads, require RD_REQ service under 1,000 µs from the last low
  source sample. The controller hard deadline is 15,000 µs, sufficient for a
  64+64-byte combined transfer at 100 kHz. Require each controller transaction
  to finish within that deadline.

After each direction, check ten-bit address-mode readback in both blocks.
Require a wire NACK for a different low address byte and a correct write,
event order and STOP at 0x32d. Capture each target's CON, SDA_HOLD and
SDA_SETUP readbacks with general call disabled and enabled.

At 400 kHz in both directions and load phases, queue two addressed transfers
in the same controller FIFO before it emits the first STOP. The controller
schedules the bus-free interval in hardware. Require 100 pairs each of
write→write, write→read, read→write and read→read per direction and phase on
each boot, with general call disabled and enabled.
Wait for the second transaction's FIFO byte or read request before servicing
the boundary. Require target activity and a raw STOP at that point, correct
data in both transfers, and `Stop, Start` between them. Finish with a second
`Stop` and no extra event. Retain the write→write, write→read and read→write
repeated-START probes, one per matching row, requiring raw RESTART_DET and a
single `Restart` boundary.

Also run 100 trials of each additional row per direction and phase on each
boot:

- Two completed one-byte writes, with general call disabled and enabled.
  Wait for the controller to finish both transfers before servicing the
  target. Require both FIFO bytes, an inactive target and a latched STOP.
  Each payload must have its own Start, Write and Stop events.
- Two queued writes with general call disabled and enabled. After sampling
  the first STOP, clear it in the lab before servicing the target to reproduce
  the lost-latch state. Require no STOP_DET or RESTART_DET in the next raw
  sample, and the same payloads and event sequence as write→write.
- A general call followed by a STOP and an addressed write, with general
  call enabled. Require GEN_CALL and STOP_DET alongside the queued payloads,
  a GeneralCall event for the first write, and Stop, Start before the second.

The trace encodes Start, Write, Read, Restart, Stop and GeneralCall as digits
1 through 6.
Apply the same 15,000 µs deadline and <1,000 µs read service bound.

Require CON = 0x2a4 with general call disabled and 0x224 with it enabled.

During the loaded phase on each boot, run a single 100 kHz read at 0x2d
yielding 0xaa and one STOP in each direction. While RD_REQ holds the read
pending, require RP1 GPIO13 and GPIO23 pad samples to remain low for at
least 100 µs, with one RP1 timer tick deducted from the elapsed interval.

Qualified SDA hold measurement is NOT RUN. On this wiring the ESP32
timestamp and pulse counters disagree even for isolated reads, and the
bench has no other qualified sub-microsecond capture for both signals.
The register readback and host timing model remain required.

I²C1 and the V7 peripherals and dual-core regressions retain their original
payload and proof checks. Count the dual-core example and the startup-probes
image as separate rows, each with its own ELF and bundle hash and cold boots.
Startup-probes requires each UART0 probe line exactly once with its
expected value, before the first heartbeat tick. Start the first client at least
10 s after the capture received PLAT_INIT. Verify the ESP32 protocol counters around the
peripherals regression and require no new peer errors.

Freeze the bounds and SHA-256 all inputs before each run, including the
non-counted diagnostic. Validate the parser on the diagnostic UART before
freezing the counted campaign. Keep runner and parsers fixed during each run.
Hold the hardware lock across backup, all boots and restoration. Require the
saved REALOS bytes to match by SHA-256 before and after. The restore boots that saved baseline
boot set (bundle `9db702c598ec0518`, `run.sh`'s restore step), whose older firmware carries a v2
note rather than the target's wire 4 layout 2 (516) note; require `REALOS_CHECK_RESULT=PASS`. Preserve failed
evidence and campaign exit status. There is no retry-to-pass rule.
