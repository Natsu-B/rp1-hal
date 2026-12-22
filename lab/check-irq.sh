#!/bin/sh
# Linux side of the interrupt proof (lab/irq-proof): publish SHM, serve the first 1000
# ping requests after proc1's IRQ acknowledges the force, then run the SHM and ring proofs.
# Strict like check-shm.sh: every step has a time limit, and the script ends with exactly one
# `IRQ_CHECK_RESULT=PASS|FAIL`, then `IRQ_CHECK_END`. The host decides with lab/verify-irq.py.
export PATH=/bin
busybox --install -s /bin
FAILED=
fail() { echo "CHECK_FAIL $1"; FAILED="$FAILED $1"; }
# limit SECONDS CMD...: run CMD, kill it after SECONDS (rc 137).
limit() {
    secs=$1; shift
    "$@" &
    pid=$!
    ( sleep "$secs"; kill -9 "$pid" 2>/dev/null ) &
    watchdog=$!
    wait "$pid"
    rc=$?
    kill "$watchdog" 2>/dev/null
    wait "$watchdog" 2>/dev/null
    return $rc
}
# dt_disabled NAME NODE: RP1 owns the block, so Linux's node must exist and be disabled
# (a missing status property means okay).
dt_disabled() {
    found=
    for path in $(find /sys/firmware/devicetree/base -name "$2"); do
        st=$(cat "$path/status" 2>/dev/null)
        echo "$1_DT=$path status=${st:-none}"
        found=1
        [ "$st" = disabled ] || fail "$1_dt"
    done
    [ -n "$found" ] || { echo "$1_DT=missing"; fail "$1_dt"; }
}
profile=${1:-proc1}
case "$profile" in
    proc0|proc1|local-i2c) ;;
    *) echo "usage: check-irq.sh [proc0|proc1|local-i2c]" >&2; exit 2 ;;
esac
# step NAME SECONDS ARGS...: one shm-linux proof with a time limit.
step() {
    name=$1 secs=$2; shift 2
    limit "$secs" /bin/shm-linux "$@"
    rc=$?; echo "${name}_RC=$rc"; [ $rc -eq 0 ] || fail "$name"
}
finish() {
    if [ -z "$FAILED" ]; then
        echo IRQ_CHECK_RESULT=PASS
    else
        echo "IRQ_CHECK_RESULT=FAIL$FAILED"
    fi
    echo IRQ_CHECK_END
    [ -z "$FAILED" ]
}
echo IRQ_CHECK_BEGIN
echo "IRQ_CHECK_PROFILE=$profile"
uname -a
insmod /bin/uio.ko
insmod /bin/uio_pdrv_genirq.ko of_id=generic-uio
# The nonce ties this console to the UART0 lines of the same boot.
nonce=$(lab-word read command) || fail nonce
echo IRQ_NONCE="$nonce"
dt_disabled I2C1 i2c@74000
if [ "$profile" = local-i2c ]; then
    finish
    exit $?
fi
L= D=
for x in /sys/class/uio/uio*; do
    n=$(cat "$x/name")
    echo "UIO $x $n"
    case "$n" in rp1:link) L=/dev/${x##*/};; rp1:doorbell) D=/dev/${x##*/};; esac
done
[ -n "$L" ] && [ -n "$D" ] || fail uio
dt_disabled SPI0 spi@50000
if [ "$profile" = proc0 ]; then
    step SHM_READY 30 ready
    step DOWN0IRQ 60 down0-irq 10000
    step RINGIRQ0 180 host0-irq 100000
    /bin/linux-status
    limit 10 /bin/linux-status --health 1000
    rc=$?; echo LINUX_STATUS_RC=$rc; [ $rc -eq 0 ] || fail linux_status
    step MIXIRQ 120 mix-irq 100000
    step IRQ_LISTENER 120 irq-listener
    grep -E 'rp1|uio' /proc/interrupts
    dmesg | grep -E 'SError|abort|fault|WARN'
    finish
    exit $?
fi
limit 30 /bin/shm-linux probe-only
rc=$?; echo SHM_PROBE_RC=$rc; [ $rc -eq 0 ] || fail shm_probe
limit 30 /bin/shm-linux ping
rc=$?; echo PING_BEFORE_RC=$rc; [ $rc -eq 0 ] || fail ping_before
# The full-window probe ran on this cold boot, before publishing Ready.
limit 600 /bin/shm-linux workload 1000000
rc=$?; echo SHM_RC=$rc; [ $rc -eq 0 ] || fail shm
limit 30 /bin/shm-linux ping
rc=$?; echo PING_AFTER_RC=$rc; [ $rc -eq 0 ] || fail ping_after
step DOWNIRQ 300 down-irq 1000000
step DOWNIRQ_MORE 120 down-irq --max 1 --burst 128 100000
# Writers killed at random moments (5..200 ms into their streams) must do no harm: the next
# full run still goes through. That run sends, so it does not show the opening notify; the
# open-only step below does.
i=0
while [ $i -lt 50 ]; do
    /bin/shm-linux down-irq --stream-only 100000000 &
    pid=$!
    # ash's 15-bit RANDOM tops out at 32767.
    usleep $((5000 + RANDOM * 195000 / 32767))
    kill -9 "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    i=$((i + 1))
done
echo "DOWNIRQ_KILLS=$i"
step DOWNIRQ_KILL 60 down-irq 10000
[ $rc -eq 0 ] && echo DOWNIRQ_KILL_PASS
# A writer that dies between its publish and its doorbell leaves messages that the sleeping
# reader was never told about (UNRUNG checks they stay unread for the stall window). The next
# writer only opens the ring and sends nothing: its opening notify alone must get the reader
# through them within the stall window.
step DOWNIRQ_UNRUNG 30 down-irq --publish-only 8
step DOWNIRQ_REOPEN 30 down-irq --open-only 8
# Record only: not part of the result.
limit 30 /bin/shm-linux controls
echo "CONTROLS_RC=$?"
grep -E 'rp1|uio' /proc/interrupts
dmesg | grep -E 'SError|abort|fault|WARN'
finish
