//! Direct register probes for the pre-enable and active-channel IRQ behaviour.

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::{
    dma::{BusAddr, Pool},
    pac::{
        PIO,
        dw_axi_dmac::{BASE, cfg2, ch, common, ctl_h, ctl_l, int},
    },
};

use super::{
    CAPACITY, CTRL, FLEVEL, OWNER, TERMINAL, observe::channel, park, read, read_marker, reset_sm,
    status, tick, until, write, write_log,
};

const NVIC_PENDING: usize = 0xe000_e204;
const NVIC_CLEAR_PENDING: usize = 0xe000_e284;
const NVIC_ENABLE: usize = 0xe000_e104;
const IRQ40: u32 = 1 << 8;
const RESERVED: u32 = 0x07c0_8004;
const TX_DREQ: usize = CTRL + 0xe4;
const DMAC_ON: u32 = common::CFG_DMAC_EN | common::CFG_INT_EN;

static ENTRIES: AtomicU32 = AtomicU32::new(0);
static CLEAR_ON: AtomicU32 = AtomicU32::new(1);
static ISR_STATUS: AtomicU32 = AtomicU32::new(0);
static ISR_CHEN: AtomicU32 = AtomicU32::new(0);
static ISR_AFTER: AtomicU32 = AtomicU32::new(0);

pub(super) fn interrupt() {
    let entry = ENTRIES.load(Relaxed) + 1;
    ENTRIES.store(entry, Relaxed);
    let raw = status(0);
    ISR_STATUS.store(raw, Relaxed);
    ISR_CHEN.store(read(BASE + common::CHEN), Relaxed);
    if entry >= CLEAR_ON.load(Relaxed) {
        write(channel(0) + ch::INTCLEAR, raw);
        ISR_AFTER.store(status(0), Relaxed);
    }
}

fn mmio(offset: usize) -> u32 {
    read(BASE + offset)
}

fn configure(src: BusAddr, dst: BusAddr, tx: bool, signal: u32) {
    let c = channel(0);
    assert_eq!(mmio(common::CHEN) & 1, 0);
    for (offset, addr) in [(ch::SAR, src.0), (ch::DAR, dst.0)] {
        write(c + offset, addr as u32);
        write(c + offset + 4, (addr >> 32) as u32);
    }
    write(c + ch::BLOCK_TS, 256);
    write(c + ch::BLOCK_TS + 4, 0);
    write(
        c + ch::CTL_L,
        ctl_l::NONPOSTED_LAST_WRITE_EN
            | (2 << ctl_l::SRC_TR_WIDTH_SHIFT)
            | (2 << ctl_l::DST_TR_WIDTH_SHIFT)
            | if tx { ctl_l::DINC_NOINC } else { 0 },
    );
    write(c + ch::CTL_H, ctl_h::ARLEN_EN | ctl_h::AWLEN_EN);
    write(
        c + ch::CFG_L,
        if tx { 56 << cfg2::DST_PER_SHIFT } else { 0 },
    );
    write(
        c + ch::CFG_H,
        cfg2::HS_SEL_SRC
            | if tx {
                cfg2::TT_FC_MEM_TO_PER << cfg2::TT_FC_SHIFT
            } else {
                cfg2::HS_SEL_DST
            },
    );
    write(c + ch::INTSTATUS_ENA, TERMINAL | int::CH_SUSPENDED);
    write(c + ch::INTSIGNAL_ENA, signal);
}

fn enable(tx: bool) {
    if tx {
        write(TX_DREQ, (1 << 31) | 7);
    }
    write(BASE + common::CHEN, 0x101);
}

fn release_tx() {
    write(CTRL, 0x101);
}

fn clean() {
    assert_eq!(mmio(common::CHEN) & 1, 0);
    write(TX_DREQ, 0);
    write(CTRL, 0);
    write(channel(0) + ch::INTSIGNAL_ENA, 0);
    write(channel(0) + ch::INTCLEAR, int::ALL);
    write(NVIC_CLEAR_PENDING, IRQ40);
}

fn active_writes(src: BusAddr, dst: BusAddr, seq: u8) -> bool {
    let c = channel(0);
    clean();
    reset_sm(0);
    configure(src, dst, true, int::DMA_TFR_DONE);
    enable(true);
    assert!(until(1000, || read(FLEVEL) & 0xf == 8) || mmio(common::CHEN) & 1 != 0);
    let mut pass = true;
    let mut rows = [[0; 7]; 8];
    for (row, (addr, value)) in rows.iter_mut().zip([
        (c + ch::INTSIGNAL_ENA, TERMINAL),
        (c + ch::INTSIGNAL_ENA, 0),
        (c + ch::INTSTATUS_ENA, int::ALL_ERR),
        (
            c + ch::CFG_H,
            read(c + ch::CFG_H) ^ (1 << cfg2::PRIORITY_SHIFT),
        ),
        (BASE + common::CFG, common::CFG_DMAC_EN),
        (BASE + common::CFG, DMAC_ON),
        (BASE + common::COMMON_INTSIGNAL_ENA, 1 << 1),
        (BASE + common::COMMON_INTSIGNAL_ENA, 0),
    ]) {
        let before = read(addr);
        write(addr, value);
        *row = [
            value,
            before,
            read(addr),
            status(0),
            mmio(common::COMMON_INTSTATUS),
            mmio(common::CHEN),
            mmio(common::INTSTATUS),
        ];
    }
    for (op, [write, before, after, status, common, chen, pending]) in rows.into_iter().enumerate()
    {
        log!("D_IRQ_P1 core={OWNER} seq={seq} op={op} write={write:08x} before={before:08x} after={after:08x} status={status:08x} common={common:08x} chen={chen:08x} pending={pending:08x}\n").unwrap();
        pass &= chen & 1 == 1;
        if op < 2 {
            pass &= before == after && after == (RESERVED | int::DMA_TFR_DONE);
        }
    }
    // Keep the previous DMA_TFR status latched, start another held TX, and
    // check whether W1C works with CHEN set.
    write(BASE + common::CFG, common::CFG_DMAC_EN);
    release_tx();
    pass &= until(1000, || {
        mmio(common::CHEN) & 1 == 0 && read_marker(0).is_some()
    });
    write(CTRL, 0);
    reset_sm(0);
    configure(src, dst, true, int::DMA_TFR_DONE);
    enable(true);
    let before = status(0);
    write(c + ch::INTCLEAR, int::DMA_TFR_DONE);
    let after = status(0);
    let chen = mmio(common::CHEN);
    log!("D_IRQ_P1_CLEAR core={OWNER} seq={seq} chen={chen:08x} before={before:08x} after={after:08x} common={:08x}\n", mmio(common::COMMON_INTSTATUS)).unwrap();
    pass &= chen & 1 != 0 && before & int::DMA_TFR_DONE != 0 && after & int::DMA_TFR_DONE == 0;
    release_tx();
    pass &= until(1000, || {
        mmio(common::CHEN) & 1 == 0 && read_marker(0).is_some()
    });
    clean();
    pass
}

fn delivery(src: BusAddr, dst: BusAddr, tx: bool, clear_on: u32) -> bool {
    let c = channel(0);
    clean();
    reset_sm(0);
    ENTRIES.store(0, Relaxed);
    CLEAR_ON.store(clear_on, Relaxed);
    ISR_STATUS.store(0, Relaxed);
    ISR_CHEN.store(0, Relaxed);
    ISR_AFTER.store(u32::MAX, Relaxed);
    configure(src, dst, tx, TERMINAL);
    let signal = read(c + ch::INTSIGNAL_ENA);
    write(BASE + common::CFG, DMAC_ON);
    write(NVIC_ENABLE, IRQ40);
    enable(tx);
    let active = mmio(common::CHEN) & 1;
    if tx {
        release_tx();
    }
    let delivered = until(1000, || ENTRIES.load(Relaxed) >= clear_on);
    let start = tick();
    while tick().wrapping_sub(start) < 1000 {
        core::hint::spin_loop();
    }
    let marker = !tx || until(1000, || read_marker(0) == Some(9));
    let entries = ENTRIES.load(Relaxed);
    let chen = ISR_CHEN.load(Relaxed);
    let status = ISR_STATUS.load(Relaxed);
    let after = ISR_AFTER.load(Relaxed);
    let pending = read(NVIC_PENDING) & IRQ40;
    let common = mmio(common::INTSTATUS);
    log!("D_IRQ_P2 core={OWNER} tx={} words=257 clear_on={clear_on} signal={signal:08x} active={active} entries={entries} chen={chen:08x} status={status:08x} after={after:08x} pending={pending:08x} common={common:08x} data={}\n", u8::from(tx), u8::from(marker)).unwrap();
    clean();
    signal & TERMINAL == TERMINAL
        && (!tx || active == 1)
        && delivered
        && marker
        && entries == clear_on
        && chen & 1 == 0
        && status & TERMINAL == int::DMA_TFR_DONE
        && after == 0
        && pending == 0
        && common & 1 == 0
}

pub(super) fn run(pool: &mut Pool<2>) -> ! {
    let mut src = pool.lease(0, CAPACITY).unwrap();
    let dst = pool.lease(1, CAPACITY).unwrap();
    for word in src.as_mut_slice().chunks_exact_mut(4) {
        word.copy_from_slice(&1u32.to_le_bytes());
    }
    src.as_mut_slice()[..4].copy_from_slice(&256u32.to_le_bytes());
    let source = BusAddr::from_proc(src.as_slice().as_ptr() as usize).unwrap();
    let destination = BusAddr::from_proc(dst.as_slice().as_ptr() as usize).unwrap();
    let fifo = BusAddr::from_proc(PIO::PTR.addr()).unwrap();
    let mut pass = true;
    for seq in 1..=10 {
        pass &= active_writes(source, fifo, seq);
    }
    write(BASE + common::COMMON_INTSIGNAL_ENA, 0);
    pass &= delivery(source, fifo, true, 1);
    pass &= delivery(source, destination, false, 1);
    pass &= &src.as_slice()[..1028] == &dst.as_slice()[..1028];
    pass &= delivery(source, fifo, true, 2);
    log!(
        "D_IRQ_DIAGNOSTIC_END core={OWNER} pass={}\n",
        u8::from(pass)
    )
    .unwrap();
    park()
}
