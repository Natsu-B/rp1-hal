# Motor baselines (M0, M5)

HW (2026-11-30). The counted rows passed their [bounds](HW-BOUNDS.md).
They bound less than their names suggest.

- M0 reads the 1 µs timer. All 500,000 samples were 0 ticks late and spanned 1 tick, so the
  trace carries no distribution. The 2 µs mask maximum is 1 tick measured plus 1 tick of
  quantization. No competing load was added, the interrupt ran at priority 2, and the
  external GPIO trace covers the first 0.63 s of 100 s.
- M5 IRQ is the RTT of the IRQ configuration. Its 5,000 RPCs (13.371 µs p99) counted zero
  Linux UIO wakes. The path RP1 took for each sample was not measured. Three control samples
  outside the RTT set counted a UIO wake, each after more than 2 ms.
