# I²C target hardware acceptance

Count exactly two cold boots of the same target ELF and boot bundle. Require
distinct Linux boot IDs, `power-on-reset 1`, successful loader and DT checks,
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

During the loaded phase on each boot, use the ESP32 observer on GPIO34 (SCL)
and GPIO4 (SDA), with both inputs floating. Capture a single 100 kHz read at
0x2d yielding 0xaa in each direction. Keep the bus idle after the probe
until the host stops the capture. Delay the reply by 100 µs to exercise
RD_REQ clock stretching. Require a full decode, agreement with independent
PCNT edge counts, at least 100 µs measured SCL low during RD_REQ, and at
least 300 ns between the digital SCL falling edge and each of the four
target SDA falling data edges after subtracting one 80 MHz capture tick.
The digital probe gives bench edge timing at the ESP32 input thresholds.

I²C1 and the V7 peripherals and dual-core regressions retain their original
payload and proof checks. Verify the ESP32 protocol counters around the
peripherals regression and require no new peer errors.

SHA-256 all campaign inputs before any boot. Keep runner and parsers fixed.
Hold the hardware lock across backup, all boots and restoration. Require the
saved REALOS bytes to match by SHA-256 before and after, boot bundle
`9db702c598ec0518`, and require `REALOS_CHECK_RESULT=PASS`. Preserve failed
evidence and campaign exit status. There is no retry-to-pass rule.
