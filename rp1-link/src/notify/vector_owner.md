Single core-local owner of the RP1 → Linux vector (MSI-X vector 29, through `MSIX_CFG.TEST`;
`TIMER.ALARM3` is its taken-over source).

Declaring `host_irq = true` on one core gives that core's resources a `host_irq: VectorOwner`
field; nothing else can make one. The generated IRQ rings of that core pulse the vector through
it. The firmware's service loop uses it to relay terminal states (panic, fault, stop) of both
cores to Linux, usually through [`TerminalRelay`], or directly with
[`pulse_terminals`](Self::pulse_terminals). Pulsing requires live PCIe (the platform started and
the link enabled).
