use super::*;
use rp1_hal::pac::dw_axi_dmac::{cfg2, ctl_h, ctl_l};

const PIO: usize = 0xf000_0000;
const FIFO: usize = PIO + 0x14;
const SHIFTCTRL: usize = PIO + 0xd4;
const PC: usize = PIO + 0xd8;
const INSTR: usize = PIO + 0xdc;
const CHEN: usize = BASE + common::CHEN;
const ABORT: usize = BASE + common::CHEN_H;
const EN: u32 = 1;
const EN_WE: u32 = 1 << common::CHEN_WE_SHIFT;
const SUSP: u32 = 1 << common::CHEN_SUSP_SHIFT;
const SUSP_WE: u32 = 1 << common::CHEN_SUSP_WE_SHIFT;
const TX_REQUEST: u32 = DREQ_EN | 7;

#[derive(Clone, Copy)]
struct Trace {
    start: u32,
    end: u32,
    chen: u32,
    abort: u32,
    int: u32,
    sar: u32,
    progress: u32,
    data: u32,
    pio: u32,
    dreq: u32,
    level: u32,
    debug: u32,
    pc: u32,
}

impl Trace {
    fn read(start: u32) -> Self {
        Self {
            start,
            chen: read(CHEN),
            abort: read(ABORT),
            int: read(dma_reg::<0>(ch::INTSTATUS)),
            sar: read(dma_reg::<0>(ch::SAR)),
            progress: read(dma_reg::<0>(ch::STATUS)),
            data: read(dma_reg::<0>(ch::STATUS + 4)),
            pio: read(PIO),
            dreq: read(ctrl(0, false)),
            level: read(FLEVEL),
            debug: read(FDEBUG),
            pc: read(PC),
            end: tick(),
        }
    }

    fn print(self, case: u8, event: &str) {
        log!(
            "PIO_TX_TRACE case={case} event={event} start={} end={} chen={:#x} abort={:#x} int={:#x} sar={:#x} progress={} data={} ctrl={:#x} dmatx={:#x} flevel={:#x} fdebug={:#x} pc={}\n",
            self.start, self.end, self.chen, self.abort, self.int, self.sar,
            self.progress, self.data, self.pio, self.dreq, self.level, self.debug, self.pc
        ).unwrap();
    }
}

fn channel(src: u32, dest: u32, n: u32) {
    for (offset, value) in [
        (ch::SAR, src),
        (ch::SAR + 4, 0xc0),
        (ch::DAR, dest),
        (ch::DAR + 4, 0xc0),
        (ch::BLOCK_TS, n - 1),
        (ch::BLOCK_TS + 4, 0),
        (
            ch::CTL_L,
            ctl_l::NONPOSTED_LAST_WRITE_EN | ctl_l::DINC_NOINC | 0x1200,
        ),
        (ch::CTL_H, ctl_h::ARLEN_EN | ctl_h::AWLEN_EN),
        (ch::CFG_L, 56 << cfg2::DST_PER_SHIFT),
        (ch::CFG_H, cfg2::TT_FC_MEM_TO_PER | cfg2::HS_SEL_SRC),
        (ch::INTSTATUS_ENA, int::ALL),
        (ch::INTSIGNAL_ENA, 0),
        (ch::INTCLEAR, int::ALL),
    ] {
        write(dma_reg::<0>(offset), value);
    }
    write(CHEN, EN | EN_WE);
}

fn fill() {
    for _ in level(0, false)..8 {
        write(FIFO, PREFILL);
    }
}

fn pull() {
    if level(0, false) != 0 {
        write(INSTR, 0x8080); // PULL NOBLOCK
    }
}

fn hold(start: u32) {
    while elapsed(start, tick()) < WINDOW {}
}

fn pump(ready: impl Fn() -> bool) {
    let start = tick();
    while !ready() && elapsed(start, tick()) < WINDOW {
        pull();
    }
}

fn idle() -> bool {
    read(CHEN) & EN == 0
}

fn ack(src: u32) {
    assert!(idle());
    write(ctrl(0, false), DREQ_EN | 31);
    let _ = read(ctrl(0, false));
    write(ctrl(0, false), 0);
    channel(src, src, 1);
    let start = tick();
    while !idle() && elapsed(start, tick()) < WINDOW {}
    assert!(idle());
    assert!(read(dma_reg::<0>(ch::INTSTATUS)) & int::DMA_TFR_DONE != 0);
}

pub(super) fn run(lease: &mut Lease<'_>) {
    let data = lease.as_mut_slice();
    data.fill(0x68);
    let src = data.as_ptr() as u32;
    write(PIO, 0);
    write(SHIFTCTRL, 0);
    write(ctrl(0, false), 0);

    Trace::read(tick()).print(0, "masked-empty");
    write(ctrl(0, false), 1 << 30);
    Trace::read(tick()).print(0, "write-bit30");
    fill();
    write(ctrl(0, false), TX_REQUEST);
    Trace::read(tick()).print(0, "enabled-full");
    pull();
    Trace::read(tick()).print(0, "enabled-spare");
    fill();
    Trace::read(tick()).print(0, "enabled-refill");
    write(ctrl(0, false), 0);
    Trace::read(tick()).print(0, "masked-latched");
    ack(src);
    Trace::read(tick()).print(0, "masked-acked");

    for case in 1..=3 {
        fill();
        write(FDEBUG, u32::MAX);
        channel(src, rp1_hal::pac::PIO::PTR.addr() as u32, 257);
        write(ctrl(0, false), TX_REQUEST);
        hold(tick());
        Trace::read(tick()).print(case, "active-full");
        log!(
            "PIO_TX_CFG case={case} cfg_l={:#x} cfg_h={:#x} ctl_l={:#x} ctl_h={:#x} dar={:#x}\n",
            read(dma_reg::<0>(ch::CFG_L)),
            read(dma_reg::<0>(ch::CFG_H)),
            read(dma_reg::<0>(ch::CTL_L)),
            read(dma_reg::<0>(ch::CTL_H)),
            read(dma_reg::<0>(ch::DAR)),
        )
        .unwrap();
        match case {
            1 => {
                write(ctrl(0, false), 0);
                let start = tick();
                write(CHEN, EN_WE);
                hold(start);
                Trace::read(start).print(case, "disable-masked-full");
                let start = tick();
                pump(idle);
                Trace::read(start).print(case, "disable-masked-pull");
                let start = tick();
                write(ctrl(0, false), TX_REQUEST);
                pump(idle);
                Trace::read(start).print(case, "disable-enabled-pull");
            }
            2 => {
                let start = tick();
                write(CHEN, SUSP_WE | SUSP);
                hold(start);
                Trace::read(start).print(case, "suspend-enabled-full");
                let start = tick();
                pump(|| read(dma_reg::<0>(ch::INTSTATUS)) & int::CH_SUSPENDED != 0);
                Trace::read(start).print(case, "suspend-enabled-pull");
                let start = tick();
                write(ctrl(0, false), 0);
                write(CHEN, EN_WE);
                hold(start);
                Trace::read(start).print(case, "suspend-disable");
                write(CHEN, SUSP_WE);
            }
            _ => {
                write(ctrl(0, false), 0);
                let start = tick();
                write(ABORT, EN_WE | EN);
                hold(start);
                Trace::read(start).print(case, "abort-masked-full");
                let start = tick();
                pump(|| false);
                Trace::read(start).print(case, "abort-masked-pull");
            }
        }
        if case < 3 && idle() {
            ack(src);
            Trace::read(tick()).print(case, "masked-acked");
        } else {
            break;
        }
    }
    log!("PIO_TX_TRACE_END\n").unwrap();
}
