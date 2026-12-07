# PWM loopback diagnostic (`pwm-loopback`)

`pwm-loopback` is a separate, focused firmware example. See [the PWM API, register evidence
and HW test plan](../../docs/pwm.md). It reserves PWM0 as one block and reports two GPIO loopbacks
through UART counters while proc0 services SCMI.

| Build | Verifier | Evidence |
|---|---|---|
| default | `lab/verify-pwm.py --uart0 CAPTURE` | [PWM0 loopback results](../../docs/pwm.md#pwm0-loopback-results-hw-2026-11-05) |
| `--features motor-api` | `lab/verify-motor-api.py --uart0 CAPTURE` | [docs/pwm.md](../../docs/pwm.md) |
| `--features reload-test` (PWM0 handled on proc0), `reload-swapped` (on proc1) | `verify-reload.py UART0 PWM0_CORE` | [Reload wait](../../docs/pwm.md#reload-wait) |

`verify-reload.py` needs one `PWM_RELOAD_PERIOD` (1,000 waits) and one `PWM_RELOAD_TIMEOUT`
(100 deadline retirements) row for each of the two phases, PWM0 and PWM1 and their four
channels, with no stray entry, and the handler on `PWM0_CORE` for PWM0 and on the other core
for PWM1. Hardware procedures copy it on its own, so it does not import `lab/labverify`. Host
test: `lab/test_verify_pwm_reload.py`.
