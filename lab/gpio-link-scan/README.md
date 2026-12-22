# RP1 GPIO link scan

The default build drives one approved CM5 bank 0 pin at a time while an
ESP32 or other input-only receiver observes the signal. The lab boot bundle
reserves GPIO4–13 and GPIO16–27 for proc1. Confirm the bench wiring and Linux pin ownership
before issuing a drive command.

Linux writes the command with `lab-word write command VALUE`. The results
begin at byte offset 0x400 of the RP1 link page as little-endian 32-bit
words, which Linux only reads. Word 0 is unused. Command bits 31:16
are a fresh, nonzero sequence, bits 12:8 select a bank 0 pin for drive
commands, and bits 7:0 select the operation.

| Operation | Value | Action |
| --- | ---: | --- |
| Check bias | 1 | Test the candidate inputs with both weak pulls. |
| Drive with pull-down bias | 2 | Drive a pin admitted by the last bias check. |
| Drive with pull-up bias | 3 | Drive a pin admitted by the last bias check. |

The ready value in word 1 is 0x47505343. Word 2 echoes the command when
complete. Words 3–6 hold the pad park error mask, admitted pin mask,
operation result (1 means success), and baseline level mask. For drive
commands words 7–24 hold six triples of pulse start time, duration in
microseconds, and RP1 GPIO levels sampled halfway through the pulse. The
first, third, and fifth pulses are high. The other pulses are low.

Each drive pulse uses a 7 ms RP1 timer deadline. All other candidate pads
stay inputs, including the opposite end of a loopback. At completion the
lab parks the pins with output and pulls disabled.

## GPIO edge events (`--features edges`)

**STATIC; no hardware run recorded.** This variant checks `EdgeCell` and its
polling and WFE waits on proc1, with a raw GPIO interrupt as the comparison.

```sh
cargo rp1 build -p gpio-link-scan --target thumbv7m-none-eabi --release --features edges
```

Its declaration is `edges.toml`. Of the scan's pins it reserves only GPIO12, 13,
22 and 23 for proc1, and it also declares I2C1 on GPIO2/3 for its interrupt line.
Use the ownership DT generated from this image. GPIO12 drives GPIO22 and GPIO13
drives GPIO23 through the series-resistor loopbacks. GPIO22 and 23 stay inputs, and every other device on these nets must be high impedance. The I2C1
line is only pended by software. The firmware never drives that bus.

The trigger goes through the lab window, and the operations above do not apply.
Word 1 at link offset 0x404 holds the ready value 0x47504544, which Linux only
reads. To trigger the one run of a boot, with `lab-word` from
[the lab setup](../README.md):

1. Run `lab-word check`, then read the ready value with
   `busybox devmem 0x1F0040C404 32`.
2. Run `lab-word write command <request>` once, with a nonzero decimal number.

The loader clears the lab window before each start, so any nonzero number works.

Capture UART0 at 115200 baud from before the trigger. After the run the firmware
parks the pins, then prints the trace from `GE <request> BEGIN` to
`GE <request> END PASS` or `END FAIL`. A failed run also prints its rows; rows it
did not reach are zero. `END PASS` means only that the run completed. Judge the
capture of that one boot, with any prefix before `GE` removed, from the
repository root:

```sh
python3 lab/gpio-link-scan/verify_edges.py --nonce <request> <uart0 trace>
```

The request number is decimal. Exit 0 with a last line of
`VERIFY_GPIO_EDGES_PASS` is a pass, 1 a failure and 2 insufficient evidence.
