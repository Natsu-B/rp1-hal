$3 == "F" && $6 ~ /^rp1_hal::spi::irq_wait::flush(::<0>)?$/ {
    print
    flushes++
    misplaced += ($4 != ".isram")
}
$3 == "F" && $0 ~ /::cancel_failed_flush(::<.*>)?$/ {
    print
    cancels++
    misplaced += ($4 != ".text.cold")
}
$3 == "F" && $4 == ".isram" && $0 ~ /::flush_admitted$/ { misplaced++ }
END {
    if (flushes != 1 || !cancels || misplaced) {
        print "Expected one proc0 flush in .isram and cancellation in .text.cold" > "/dev/stderr"
        exit 1
    }
}
