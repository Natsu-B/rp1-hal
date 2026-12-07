# V7 gate: example images and startup probes

STATIC: [`v7/build.sh`](build.sh) builds three images from a clean checkout and pins each
ELF. `dual-core` and `peripherals` are the examples. `startup-probes` is `ping-firmware` without
features. The builder checks the source commit and NOTE schema and rejects two labels with
one image. [`v7/package.sh`](package.sh) bundles them and compares the packaged ELFs with
the pinned ones.

```sh
bash lab/v7/build.sh "$IMAGES"
STOCK_BOOT=... ROOTFS=... INITRAMFS=... NFS_ROOT=... bash lab/v7/package.sh "$IMAGES" "$SETS"
```

Boot each image on its own from the standard NFS root and pass the capture to
`i2c-target/verify-v7.py` with the image's label. A pass of one label says nothing about another.
The verifier judges only the UART0 chunks the capture received after `force-boot` returned,
after the power-on. The previous image keeps printing until the power cut, which can break
off a line. A capture without that event or without a receive time for every byte fails.
Stage `ping/v7-dual-core.sh`, `linux-ping` and `linux-status` from the same checkout
in one guest directory. Run the gate with no arguments.
It checks 1,000 RPCs, a channel nonce echo and both cores' status over 2.2 s.

The startup-probes row adds the per-core `.bss` and `.data` checks, a two-byte
SPI0 read and an ADC0 temperature read through IRQ/WFE waits, I²C1 initialization on
proc1 and an ISRAM call. The verifier requires each of these UART0 lines exactly once, in this
order, before the link opens. The SPI bytes identify no device. The dual-core row rejects them.

```text
PLAT_INIT ok=1 ...
proc0 ready private=7 bss=0x0
proc0 spi0 10000000 Hz id=[<hex>, <hex>]
proc1 ready private=7 bss=0x0
proc1 temp_mc=<n>
```

Every row requires `proc0 received 42` after the link startup and a first heartbeat tick of at
least 10. The start-up lines come before that tick. `verify-v7.py wait-open LOG` holds the first
client until 11 s after the capture received `PLAT_INIT`. The verifier reads the send time from
the capture and requires 10 s. In the probe images the value also passed the
I²C1 initialization and the ISRAM call. The link fixtures, their features and
declarations are in [`ping-firmware`](../ping-firmware). [`ping-client`](../ping-client)
runs their Linux side and the motor baselines. Both take the command words from
[`ping`](../ping).
