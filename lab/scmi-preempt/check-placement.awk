# The sampler, the wrapper and the priority 7 handler run from ISRAM, and the measured handler is the
# product's IRQ57 in shared SRAM. Input: arm-none-eabi-objdump -t -C of the image.
$3 == "F" && $6 ~ /^scmi_preempt::(sample|wrapped57|empty|calibrate)$|^__rp1_p0_TIMER_0$/ {
    print
    fast++
    misplaced += ($4 != ".isram")
}
$3 == "F" && $6 ~ /^__rp1_p0_PROC_MISC$/ {
    print
    slow++
    misplaced += ($4 != ".text.cold")
}
END {
    if (fast != 5 || slow != 1 || misplaced) {
        print "Expected the sampler, wrapper and handler in .isram and IRQ57 in .text.cold" > "/dev/stderr"
        exit 1
    }
}
