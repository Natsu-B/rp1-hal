#!/usr/bin/env python3
"""Count the instructions of IRQ57 in a firmware ELF, one request at a time, under qemu-arm.

The handler runs as user code on plain memory that holds the registers' normal values. PROC_EVENTS
does not clear there, so every request also takes the 4 instructions that pend the next entry.
With `--relay`, IRQ57 is proc0's relay to proc1's server (`services.scmi.core = "proc1"`): one entry
with a request (it relays, resets the streak and, as above, pends the next entry) and one without.
Needs qemu-arm, arm-none-eabi-gcc and the Python package capstone.
"""

import argparse
import collections
import re
import struct
import subprocess
import tempfile
from pathlib import Path

import capstone

CLOCKS = "uart_apb uart sys slow_sys dma eth eth_tsu adc pwm0 pwm1 audio_out i2s".split()
SOURCES = (50_000_000, 100_000_000, 125_000_000, 200_000_000)
ADDRESS = re.compile(r"Trace \d+: \S+ \[\w+/(\w+)/")
REGISTER = re.compile(r"R(\d\d)=(\w{8})")
FLAGS = re.compile(r"PSR=(\w{8})")
HARNESS = r"""
typedef unsigned u32;
static long sc(long n,long a,long b,long c,long d,long e,long f){
  register long r7 asm("r7")=n; register long r0 asm("r0")=a; register long r1 asm("r1")=b;
  register long r2 asm("r2")=c; register long r3 asm("r3")=d; register long r4 asm("r4")=e;
  register long r5 asm("r5")=f;
  asm volatile("svc 0":"+r"(r0):"r"(r7),"r"(r1),"r"(r2),"r"(r3),"r"(r4),"r"(r5):"memory");
  return r0;}
static void map(u32 a,u32 n){ if((u32)sc(192,a,n,7,0x32,-1,0)!=a) sc(1,9,0,0,0,0,0); }
static void load(const char*p,u32 a){ long f=sc(5,(long)p,0,0,0,0,0),r; u32 o=0;
  if(f<0) sc(1,8,0,0,0,0,0);
  while((r=sc(3,f,a+o,4,0,0,0))>0) o+=r; }
#define W(a) (*(volatile u32*)(a))
__attribute__((noinline)) void go(void){ ((void(*)(void))HANDLER)(); }
static u32 request[7]; /* header, count, 4 arguments, held */
void _start(void){
  static const u32 regs[][2]={
    {0x40008008,1},{0x40018014,2},{0x40018018,1},{0x40018020,4},{0x40018028,1},{0x40018030,1},
    {0x40018054,0x10000840},{0x40018058,1},{0x40018060,1},
    {0x40020000,0x80000001},{0x40020004,4},{0x40020008,20},{0x4002000c,0},{0x40020010,0x51010},
    {0x40018044,0x800},{0x40018048,1},{0x40018064,0x800},{0x40018068,1},
    {0x40018134,0x800},{0x40018138,1},{0x40018144,0x800},{0x40018148,1},
    {0x40018074,0x840},{0x40018078,1},{0x40018084,0x840},{0x40018088,1},
    {0x400180a4,0x860},{0x400180a8,1},{0x400180b4,0x800},{0x400180b8,1}};
  map(0x10000000,0x4000); map(0x20000000,0x10000); map(0x40008000,0x1000); map(0x4000a000,0x2000);
  map(0x40018000,0x1000); map(0x40020000,0x1000); map(0x400ac000,0x1000); map(0xe000e000,0x1000);
  LOADS
  load("request",(u32)request);
  W(STATE)=TABLE; W(STATE+4)=12; W(STATE+8)=0; W(STATE+12)=request[6];
  for(u32 i=0;i<sizeof regs/sizeof *regs;i++) W(regs[i][0])=regs[i][1];
  RELAY
  u32 s=0x2000d7c0; W(s+4)=0; W(s+16)=1; W(s+20)=4+4*request[1]; W(s+24)=request[0];
  for(u32 i=0;i<request[1];i++) W(s+28+4*i)=request[2+i];
  go();
  u32 status=W(s+28); sc(1,W(s+4)==1?(status&0x7f):126,0,0,0,0,0);
}
"""


class Image:
    """The loadable segments and the two addresses the harness needs."""

    def __init__(self, path):
        data = path.read_bytes()
        offset, size, count = struct.unpack_from("<I", data, 28)[0], *struct.unpack_from("<HH", data, 42)
        self.segments = []
        for i in range(count):
            kind, start, address, _, length, _ = struct.unpack_from("<6I", data, offset + i * size)
            if kind == 1 and length and 0x1000_0000 <= address < 0x2001_0000:
                self.segments.append((address, data[start : start + length]))
        names = subprocess.check_output(["arm-none-eabi-nm", path], text=True).splitlines()
        symbols = {p[2]: int(p[0], 16) for p in map(str.split, names) if len(p) == 3}
        self.handler = symbols["__rp1_p0_PROC_MISC"] | 1
        # The server's state: proc0's (`scmi::irq`) or, when proc1 serves, proc1's (`scmi::proc1`).
        (self.state,) = [a for n, a in symbols.items() if re.search(r"4scmi(3irq|5proc1)5STATE$", n)]
        # The clock table starts with the name of clock 0.
        self.table = self.find(struct.pack("<II", self.find(b"uart_apb"), 8))

    def find(self, wanted):
        (found,) = [a + d.find(wanted) for a, d in self.segments if wanted in d]
        return found

    def code(self, address):
        for start, data in reversed(self.segments):
            if start <= address < start + len(data):
                return data[address - start :][:4]
        raise KeyError(hex(address))


class Counter:
    def __init__(self, image, work, relay_mode=False):
        self.image, self.work = image, work
        loads = ""
        for i, (address, data) in enumerate(image.segments):
            (work / f"segment{i}").write_bytes(data)
            loads += f'load("segment{i}",{address:#x});'
        source = HARNESS.replace("LOADS", loads)
        # The relay's bank (IO_BANK1 with its SET and CLR aliases) and the mailbox bit of the run.
        relay = "map(0x400d4000,0x4000); W(0x40008008)=request[0];" if relay_mode else ""
        source = source.replace("RELAY", relay)
        for name, value in (("HANDLER", image.handler), ("STATE", image.state), ("TABLE", image.table)):
            source = source.replace(name, hex(value))
        (work / "harness.c").write_text(source)
        flags = "-O1 -mcpu=cortex-a7 -mthumb -nostdlib -ffreestanding -w -Wl,-Ttext=0x400000 -Wl,-e,_start"
        command = ["arm-none-eabi-gcc", *flags.split(), "-o", "harness", "harness.c"]
        subprocess.run(command, cwd=work, check=True, stderr=subprocess.DEVNULL)
        self.disassembler = capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_THUMB | capstone.CS_MODE_MCLASS)
        self.disassembler.detail = True
        self.decoded = {}

    def decode(self, address):
        if address not in self.decoded:
            self.decoded[address] = next(self.disassembler.disasm(self.image.code(address), address))
        return self.decoded[address]

    def run(self, protocol, message, args, held=0):
        words = [protocol << 10 | message, len(args), *(list(args) + [0] * 4)[:4], held]
        (self.work / "request").write_bytes(struct.pack("<7I", *words))
        command = "qemu-arm -cpu max -one-insn-per-tb -d exec,cpu,nochain -D trace ./harness"
        status = subprocess.run(command.split(), cwd=self.work).returncode
        return status, *self.trace()

    def trace(self):
        """Instructions, APB reads, APB writes and stack bytes of the handler."""
        counts = collections.Counter()
        registers, pending, top, low = {}, None, None, None
        with (self.work / "trace").open() as lines:
            for line in lines:
                if match := ADDRESS.match(line):
                    pending, registers = int(match[1], 16), {}
                    continue
                registers.update((int(r), int(v, 16)) for r, v in REGISTER.findall(line))
                if pending is None or not (flags := FLAGS.search(line)):
                    continue
                pc, pending = pending, None
                if not (0x1000_0000 <= pc < 0x1000_4000 or 0x2000_0000 <= pc < 0x2001_0000):
                    continue
                top = registers[13] if top is None else top
                low = registers[13] if low is None else min(low, registers[13])
                counts["instructions"] += 1
                instruction = self.decode(pc)
                if selected(instruction, int(flags[1], 16)):
                    kind, words, address = self.access(instruction, registers)
                    if 0x4000_0000 <= address < 0x4070_0000:
                        counts[kind] += words
        return counts["instructions"], counts["read"], counts["write"], top - low

    def access(self, instruction, registers):
        """Kind, words and address of a single load or store. The handler has no other MMIO."""
        name = instruction.mnemonic
        if not name.startswith(("ldr", "str")):
            return None, 0, 0
        (memory,) = [o for o in instruction.operands if o.type == capstone.arm.ARM_OP_MEM]

        def value(register):
            if register == capstone.arm.ARM_REG_PC:
                return (instruction.address + 4) & ~3
            alias = {"sb": 9, "sl": 10, "fp": 11, "ip": 12, "sp": 13, "lr": 14}
            text = instruction.reg_name(register)
            return registers[alias[text] if text in alias else int(text[1:])]

        address = value(memory.mem.base) + memory.mem.disp
        if memory.mem.index:
            address += value(memory.mem.index) << memory.shift.value
        kind = "read" if name.startswith("ldr") else "write"
        return kind, 2 if name[3:4] == "d" else 1, address & 0xFFFF_FFFF


def selected(instruction, flags):
    """Whether a conditional instruction runs."""
    n, z, c, v = (bool(flags >> bit & 1) for bit in (31, 30, 29, 28))
    tests = (z, c, n, v, c and not z, n == v, not z and n == v, True)
    code = instruction.cc - capstone.arm.ARM_CC_EQ
    if not 0 <= code < 14:
        return True
    return tests[code // 2] != bool(code % 2)


def rates():
    """Rates around every small divider of the parents, and the ends of the range."""
    near = {s // d + e for s in SOURCES for d in (1, 2, 3, 5, 255) for e in (-1, 0, 1)}
    return sorted(near | {1, 400_000_000})


def report(counter):
    def show(name, *request, **options):
        status, instructions, reads, writes, stack = counter.run(*request, **options)
        print(f"{name:28} status={status:3} instructions={instructions} apb_reads={reads} "
              f"apb_writes={writes} stack={stack}", flush=True)

    for i, clock in enumerate(CLOCKS):
        show(f"RATE_GET {clock}", 0x14, 6, [i])
    show("RATE_GET pwm0 held", 0x14, 6, [8], held=1 << 8)
    for i, clock in enumerate(CLOCKS):
        show(f"CONFIG_SET {clock} on", 0x14, 7, [i, 1])
        show(f"CONFIG_SET {clock} off", 0x14, 7, [i, 0])
        show(f"RATE_DESCRIBE {clock}", 0x14, 4, [i, 0])
        show(f"CLOCK_ATTRIBUTES {clock}", 0x14, 3, [i])
    for message, args in ((0, []), (1, []), (2, [6]), (3, []), (4, []), (5, []), (6, [0]), (7, [0]), (7, [1])):
        show(f"BASE {message} {args}", 0x10, message, args)
    for message, args in ((0, []), (1, []), (2, [6]), (6, [99]), (9, [])):
        show(f"CLOCK {message} {args}", 0x14, message, args)
    for i, rate in enumerate((100_000_000, 50_000_000, 200_000_000, 50_000_000)):
        show(f"RATE_SET {CLOCKS[i]} same", 0x14, 5, [0, i, rate, 0])
    for i in range(4, len(CLOCKS)):
        for flags in (0, 4, 8):
            runs = [(counter.run(0x14, 5, [flags, i, rate, 0]), rate) for rate in rates()]
            (status, instructions, reads, writes, stack), rate = max(runs, key=lambda run: run[0][1])
            print(f"RATE_SET {CLOCKS[i]} flags={flags} max of {len(runs)} rates: instructions={instructions} "
                  f"rate={rate} status={status} apb_reads={reads} apb_writes={writes} stack={stack}", flush=True)


def report_relay(counter):
    """The relay's two paths. The first request word is the mailbox bit (PROC_EVENTS)."""
    for name, events in (("RELAY request", 1), ("RELAY empty", 0)):
        words = [events, 0, 0, 0, 0, 0, 0]
        (counter.work / "request").write_bytes(struct.pack("<7I", *words))
        command = "qemu-arm -cpu max -one-insn-per-tb -d exec,cpu,nochain -D trace ./harness"
        subprocess.run(command.split(), cwd=counter.work)
        instructions, reads, writes, stack = counter.trace()
        print(f"{name:28} instructions={instructions} apb_reads={reads} apb_writes={writes} "
              f"stack={stack}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path)
    parser.add_argument("--relay", action="store_true", help="IRQ57 is the relay")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        counter = Counter(Image(args.elf), Path(work), args.relay)
        (report_relay if args.relay else report)(counter)


if __name__ == "__main__":
    main()
