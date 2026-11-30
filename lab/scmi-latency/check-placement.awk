# The peer conditions and the stamps mean what their names say only with this placement.
$3 == "F" && $6 ~ /^scmi_latency::(scmi|empty|run_batch|peer::run|peer::busy_isram)$|^__rp1_p0_TIMER_0$/ {
    print
    fast++
    misplaced += ($4 != ".isram")
}
$3 == "F" && $6 ~ /^scmi_latency::peer::busy_sram$|^__rp1_p0_PROC_MISC$/ {
    print
    slow++
    misplaced += ($4 != ".text.cold")
}
END {
    if (fast != 6 || slow != 2 || misplaced) {
        print "Expected the stamps in .isram, the SRAM load and IRQ57 in .text.cold" > "/dev/stderr"
        exit 1
    }
}
