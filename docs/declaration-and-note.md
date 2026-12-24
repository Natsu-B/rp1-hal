# 宣言と `.note.rp1`（設計 B、2026-10-23 草案）

ファームが「何を持ち、Linux と何を共有するか」を、ビルド前に 1 か所で宣言する。
ビルドはそこから Rust の型・linker script・`.note.rp1` を作り、ローダーと Linux 側は note だけを読む。

```
firmware/Cargo.toml [package.metadata.rp1]
        │  build.rs（1 行: rp1_build::configure()）
        ├─▶ OUT_DIR/rp1.rs        … コアごとの Resources 型、shm ハンドル、cfg、note のバイト列
        ├─▶ OUT_DIR/rp1-layout.x  … 共有 SRAM 区画・ISRAM/DSRAM・予約の linker script
        ├─▶ OUT_DIR/rp1-app.dtbo  … Linux 用の DT overlay（§3）。ELF の .rp1.dtbo セクション（非ロード）に入る
        └─▶ cargo:rustc-cfg=...   … rp1_log など
cargo rp1 build（リンク後）: ELF 検査（設計 E）。overlay の試し当ては cargo rp1 check <elf> --dtb <file>、起動一式は cargo rp1 bundle（§4）
VPU ファーム: いつもどおり config.txt / overlay を処理し、DTB をローダーに渡す（rp1 用の設定は書かない）
ローダー:   ELF の .note.rp1 を読む → ELF の .rp1.dtbo を DTB に最後に当てる → 残りの衝突を検査 → RP1 起動 → Linux へ
Linux:      /proc/device-tree の note のコピーと UIO ノードを読む
```

## 1. 宣言の書き方

### 1.1 置き場所

- ファーム crate の `Cargo.toml` の `[package.metadata.rp1]`。別ファイルは置かない。
- ファーム crate に 1 行の `build.rs` を置く（cortex-m-rt の `memory.x` と同じ理由: linker の引数は build.rs からしか渡せない）。

```rust
// firmware/build.rs
fn main() { rp1_build::configure().unwrap(); }
```

```rust
// firmware/src/main.rs の先頭
rp1_rt::bind!();          // include!(concat!(env!("OUT_DIR"), "/rp1.rs")) → mod rp1 { ... }
```

### 1.2 全項目

```toml
[package.metadata.rp1]
schema = 4                               # 省略時も 4
startup_doorbell = 26                     # proc0 の起動 force 専用 GPIO
board = "rpi-cm5"                         # ボード表（Linux に残すピン・ブロック、DT ラベル）。rp1-build に同梱
clock = { authority = "rp1", clk_sys_hz = 200_000_000 }  # authority は "rp1" だけ（"linux" は拒否）
log = { sink = "uart0", baudrate = 115_200 }             # = システム所有の uart0 { tx = 14, rx = 15 }。省略すると log! はコンパイルエラー
stack = { proc1 = "6KiB" }                # ユーザー分のスタック（DSRAM）。省略時は各 2 KiB。proc0 には宣言の有無によらずプラットフォーム分 768 B が足される
link_page = "16KiB"                       # 共有 SRAM の Linux 用ページ。"none" なら全リングが placement = "linux"（v0.1 未実装）

[package.metadata.rp1.services]
scmi = { core = "proc0", priority = 6 }   # 任意: SCMI を処理するコア "proc0"（既定）| "proc1"、優先度 6（既定）| 7。§1.3.3
platform = "proc0"                        # 任意: プラットフォーム（クロック・PCIe）のコア。今は "proc0" だけ

[package.metadata.rp1.proc0]
gpio = [13]                              # GPIO として使うピン
wait_timer = "ALARM1"                     # proc0 の起動期限用
i2c1 = { sda = 2, scl = 3 }               # インスタンス = { 信号 = ピン }。ピンは機能表で検査（§1.4 E2）
uart2 = { tx = 4, rx = 5 }                # cts/rts は未対応（E4）

[package.metadata.rp1.proc1]
gpio = [8, 22]                            # 8 = SPI0 のチップセレクト（GPIO で駆動）
gpio_irq = [22]                          # IO_BANK0 のアプリ handler が処理
timer = ["ALARM2"]                        # タイマーのアラーム
periodic = "ALARM0"                       # 任意: 割り込みで回す周期の専用アラーム（"wait_timer" なら待ちのアラームに載せる）。§1.3.2
systick = true                            # 任意: このコアの SysTick をアプリが使う（#[interrupt(proc1)] fn SysTick() が必要）
adc = {}                                  # ピンの無いブロック
dma = { channels = [0, 2], pool = { slots = 2, bytes = 1024 } } # pool は任意（docs/dma.md）
spi0 = { sck = 11, mosi = 10, miso = 9 }  # ハードの csN は未対応（エラー）
host_irq = true                          # RP1 → Linux 割り込み（1 コアだけ、design.md §6.2）
doorbell = 27                             # Linux → このコアのドアベル（gpio / gpio_irq と重複不可）
heartbeat = { period_ms = 100 }           # 任意: このコアが rp1_rt::status::beat() を N ms ごとに呼ぶ。Linux の health 判定に使う（protocol.md §9）

[[package.metadata.rp1.shm]]
name = "down"                             # [a-z][a-z0-9_]{0,23}。UIO 名は rp1:<name>
kind = "ring"                             # "ring" | "block" | "channel" | "rpc"
direction = "linux-to-rp1"
core = "proc1"                            # M3 側でハンドルを受け取るコア
message = "protocol::Cmd"                 # リングの要素
depth = 16                                # 要素数（2 の冪）

[[package.metadata.rp1.shm]]
name = "samples"
kind = "ring"
direction = "rp1-to-linux"                # ring のみ: "rp1-to-linux" | "linux-to-rp1"
overflow = "overwrite"                    # ring のみ: "reject"（既定）| "overwrite"
placement = "reader-local"                # ring のみ: "reader-local"（既定）| "linux"（v0.1 未実装）
core = "proc1"
message = "protocol::Sample"
depth = 4096
notify = "irq"                            # irq は core の host_irq = true が要る

[[package.metadata.rp1.shm]]
name = "trace"
kind = "block"
type = "protocol::Trace"                  # block のみ
writer = "rp1"                            # "rp1" | "linux" | "both"
core = "proc0"
linux_map = "uncached"                    # "uncached" | "cached"（未実装）

[package.metadata.rp1.linux]
uio_group = "rp1"                         # UIO を開けるグループ（udev ルールを生成。読むだけのノードは 0440）
keep = { uart1 = { tx = 0, rx = 1 } }     # Linux に残すインスタンスとピン。省略時はボード既定（rpi-cm5 は uart1 0/1）。書くと既定を置き換える
gpiomem = "disable"                       # "disable"（既定）| "keep"。/dev/gpiomem0 を無効にするか（§3.3）
on_conflict = "disable"                   # "disable"（既定）| "refuse"。起動時の衝突の扱い（§3.2）
```

- 所有は**ブロックのインスタンス単位**で 1 つ（`proc0` / `proc1` / Linux）。宣言に書かれていないインスタンスとピンは Linux のもの。
- インスタンスのキー: `uart0`..`uart4`、`i2c0`..`i2c3`、`spi0`/`spi1`/`spi2`/`spi3`/`spi5`、`adc`、`pwm0`/`pwm1`、`dma`、`pio`。信号名: UART `tx rx`、
  I2C `sda scl`、SPI `sck mosi miso`（すべて必須）。UART の `cts`/`rts` は RP1 側のフロー制御が未実装なので、`proc0`/`proc1` では
  E4（`UART flow control is not supported yet`）。そのピンを GPIO として使うなら `gpio` に書く。`linux.keep` では Linux のフロー制御
  ピンとして書ける（機能表で検査し、保護する）。
- ピンは「インスタンスの信号への割り当て」から導き、bank 0 の機能表（`rp1-pinmux`、datasheet・pinctrl-rp1・HAL の表と照合）で
  検査する。生成される resources はインスタンスを型付きの `Parts`（例 `i2c::Parts<1, (Pin<2>, Pin<3>)>`）で渡し、表に無い組はコンパイルできない。
  手動組み立ても同じ builder を使い、同じ検査を受ける（`i2c::Pins::<1>::builder().sda(sda).scl(scl)` を `Parts::new` に渡す）。
  ピン、IRQ、ドライバーは所有コア内に留める。ISR と共有するドライバーには `interrupt::Slot` を使う。
  Slot の優先度上限は既定で 4。より緊急度の高い IRQ は割り込み可能なので、Slot にアクセスする IRQ は上限と同じか
  それより緊急度の低い優先度に設定する。IRQ を関数に渡すときは生成される型名（例 `rp1::proc0_irq::TIMER_0`）を使える。
- `linux.keep` はピンの保護だけ。Linux 側ノードの有効化は config.txt の `dtoverlay=`（例 `uart1-pi5`）に任せる。
  明示した `keep` はボード既定を置き換える（既定への追加ではない）。既定の UART1 を残したまま追加するなら、同じ table に `uart1` も書く
  （例 `keep = { uart1 = { tx = 0, rx = 1 }, i2c1 = { sda = 2, scl = 3 } }`）。`keep` から `uart1` を外すと GPIO 0/1 を RP1 に渡せる
  （ビルド時に警告）。

- SHM を宣言するファームは `rp1-link` に依存し、`build.rs` で共有型を登録する。共有リストを使う場合は `configure_messages::<msgs::Types>()` を呼ぶ（STATIC）。
  裸の型名はクレートルート、`protocol::Sample` は外部クレート、`crate::types::Sample` はクレート内の型を指す。
  生成コードは対象型のサイズと `Message::TYPE_ID` を登録値と照合する。各コアの `p.link.try_open()` が返すフィールド名は宣言名
  （`type` などは `r#type`）。ブロックの書き込みには `writer` で指定した所有権が必要。

HW（2026-10-30、lab ファーム = UART0（log）+ I2C1 + SPI0 + ADC を RP1、UART1 を Linux、cold boot ×3）: Linux の
`gpio-reserved-ranges` が所有ピンちょうど `<2 2 8 4 14 2 22 1 27 1>`（I2C1 2/3、SPI0 9..11 と CS 8、log 14/15、GPIO 22、27）になり、
既存の回帰（shm・doorbell・I2C・SPI・ADC・SCMI）が全て合格。同じ起動で Linux の UART1（ttyAMA1、GPIO 0/1）がホストとの
送受信の両方向で合格し、その間も RP1 の UART0 ログは出続けた。

### 名前付き channel と RPC（STATIC）

```toml
[package.metadata.rp1.proc1]
doorbell = 27
host_irq = true

[[package.metadata.rp1.shm]]
name = "ping"
kind = "rpc"
core = "proc1"
message = "Ping"
reply = "Pong"
depth = 8
notify = "irq"
```

`message` は Linux → RP1、`reply` は RP1 → Linux。両方の型を同じリストに登録する。

STATIC: ファーム、ビルドスクリプト、Linux クライアントで共有する `no_std` クレート `msgs` の例。

```rust
#![no_std]

#[derive(Clone, Copy, rp1_proto::Message)]
#[repr(C)]
#[message(name = "acme.Target.v1")]
pub struct Target {
    pub position: i32,
    pub velocity: i32,
}

pub type Ack = u32;
rp1_proto::messages!(pub Types = [Target, "msgs::Ack" => Ack]);
```

`msgs` をファームの dependencies と build-dependencies の両方に同じ feature で指定し、
`build.rs` の `main` で `rp1_build::configure_messages::<msgs::Types>().unwrap();` を呼ぶ。
STATIC: ファームの `[build-dependencies]` に `msgs` や `rp1-proto` などのクレートを追加すると、
クレートの識別子が変わり、イメージ内の関数の順序が変わることがある。
スカラーとその配列だけなら、依存を追加せずに `rp1_build::messages!` を使う。

宣言の `message = "Target"` はファームのルートで `pub use msgs::Target;` とする。
`reply = "msgs::Ack"` のような修飾名には上のようにキーを明記できる。
同じ feature で `cargo rp1 c-header --types msgs > messages.h` を実行すると、
このリストから [C11 の宣言と型 ID](c-client.md#generate-message-declarations) を生成できる。
C の型名はキーの末尾（`Target`、`Ack`）。C の RPC で使えるのは引き続き両方向とも `u32` の場合だけ。
キーは NOTE にそのまま残る。キーと [型 ID の計算に使う名前](protocol.md#6-型) は独立。
名前のない struct は従来の `configure_with_types` で使える。別の宣言ファイルを使うときは
`rp1_build::message_types::<msgs::Types>()?` の結果を `configure_with_manifest` に渡す。

エンドポイントの名前は `[a-z][a-z0-9_]{0,20}`。`channel` は `depth = { dn = 16, up = 64 }` も選べる。
schema 4 では `notify` は既定で両方向 `irq`。`notify = { dn = "irq", up = "poll" }` で個別に指定できる。
`irq` の dn には `doorbell`、up には同じコアの `host_irq` が必要。ドアベルのピンは
`doorbell` が所有する。`direction`・`overflow`・`writer`・`type`・`placement` は省く。

1 項目につき 2 つの物理領域を数える（上限は合計 32）。UIO は `rp1:ping-dn`、`rp1:ping-up`。
生成される `rp1::link::Ping` は `Proc1Link::ping` の型。Linux は `fw.client("ping")` で開く。
`channel` は `fw.channel(name)` で開く。

### 1.3 語彙（所有の単位）

| 種類 | 名前の例 | 単位 | 付いてくるもの |
|---|---|---|---|
| インスタンス | `uart0`..`uart4`、`i2c0`..`i2c3`、`spi0`/`spi1`/`spi2`/`spi3`/`spi5`、`adc` | インスタンス全体。信号ごとのピン | IRQ 線、リセットビット、クロック、ラッパー `+0x108`、割り当てたピン |
| ブロックの一部 | `timer = ["ALARM0".."ALARM3"]` | アラーム単位。タイマーの計数値は全員が読める | 該当 IRQ（26..29） |
| 周期のアラーム | `periodic = "ALARMn"`（コアごとに 1 本）/ `periodic = "wait_timer"` | アラーム単位（`timer` と同じ所有） | `"ALARMn"`: リソース `periodic: rp1_hal::timer::Alarm<n>` と IRQ（26..29）。`"wait_timer"`: 何も足さない |
| SysTick | `systick = true` | コアごと（各コアに 1 個、所有の衝突は無い） | リソース `systick: rp1_hal::systick::SysTick<CORE>`、そのコアの `fn SysTick()` |
| ピン | `gpio = [..]`、`gpio_irq = [..]` | ピン単位（funcsel、pad、SYS_RIO、イベント選択） | — |
| RP1 → Linux 割り込み | `host_irq = true`（1 コアだけ） | MSI-X vector 29 の `MSIX_CFG.TEST`（`TIMER.ALARM3` も所有） | リソース `host_irq: rp1_link::notify::VectorOwner`、そのコアの `notify = "irq"` rp1-to-linux 端点、overlay の `rp1:irq` UIO |
| Linux → RP1 ドアベル | `doorbell = N`（コアごとに 1 本、N は 0..=27） | そのコアの `PROCn_INTF` の bit N とピン N（パッドは使わない） | リソース `doorbell: rp1::DoorbellK`（`rp1_link::notify::Doorbell<N, K>`。IRQ リングの受信は `WakeDoorbellK`）、そのコアの `IO_BANK0` 線、`notify = "irq"` linux-to-rp1 端点、note LINK のピン。`Pin` / `PinIrq` は作らない |
| バンク | 自動 | ピンを 1 本でも持つと、そのバンクの電圧設定は読むだけ | — |
| システム | `log`、`clock.authority = "rp1"` | RP1 全体（コアに属さない） | UART0 と GPIO 14/15 / クロック生成器 |
| Linux | `linux.keep`（省略時はボード既定。書くと既定を置き換える） | インスタンスとピン | 宣言できない（E3/E4） |

PCIe、mailbox ch0（SCMI 用）、共有 SRAM の予約域は、ボード表が「RP1 システム」として固定で持ち、宣言はできない。
rpi-cm5 のボード表は GPIO 28..53（ETH_RST_N、VBUS など）と Ethernet・USB・PCIe を Linux に残す（PIO は宣言でき、標準の Linux PIO ノードは無効にする。DMA は 2026-11-05 から宣言できる。宣言しなければ Linux のまま。`dmas` で `rp1_dma` を使う有効なノードは衝突として扱う。[dma.md](dma.md)）。この「Linux に要る
ブロック」の表は、ビルドの宣言検査とローダーの保護ノード（§3.2）が共有する。
宣言しなかったブロック（PIO を除く）は、`rp1_hal::linux_blocks` が標準ファームと同じようにリセットを解除し、クロックと
割り込み出力イネーブル（ETH_CFG INTE、I2C / SPI の `+0x108` など: [interrupts.md](interrupts.md) §3）を設定してから Linux に渡す。

### 1.3.1 コアごとの割り込み所有

STATIC（2026-11-27）: `ProcNResources.irq` は、宣言でそのコアに割り当てた `Binding<Source, IRQ, CORE>` と `gpio_irq` の各ピンの `PinIrq` を持つ。既存の NVIC 操作は `Line<IRQ>` への参照で使える。

| 宣言 | `ProcNIrq` のフィールド |
|---|---|
| `timer = ["ALARMn"]` | `TIMER_n: Binding<AlarmIrq<n>, {26+n}, CORE>` |
| `periodic = "ALARMn"` | `TIMER_n: Binding<AlarmIrq<n>, {26+n}, CORE>`（アラームはリソース `periodic`） |
| `systick = true` | なし（例外 15 は NVIC の線ではない）。`#[interrupt(procN)] fn SysTick()` を許す |
| `gpio_irq = [..]`（空でない） | `IO_BANK0: Binding<Bank0Irq, 0, CORE>` と、各ピンの `gpioN: rp1_hal::gpio::PinIrq<N, CORE>` |
| UART / SPI / I2C / PWM と同じコアの `wait_timer` | インスタンスの Parts（PWM は Token）が線を所有し、ハンドラを生成 |
| raw `uart0`..`uart4` | IRQ25（UART0）、IRQ42〜45（UART1〜4） |
| raw `i2c0`..`i2c3` | `I2Cn: Binding<BlockIrq<ID>, {7+n}, CORE>` |
| raw `spi0` / `spi1` / `spi3` | `SPIn: Binding<BlockIrq<ID>, {19+n}, CORE>` |
| raw `spi2` / `spi5` | `SPI2: Binding<BlockIrq<18>, 21, CORE>`、`SPI5: Binding<BlockIrq<21>, 24, CORE>` |
| raw `pwm0` / `pwm1` | `PWM0: Binding<BlockIrq<48>, 5, CORE>` / `PWM1: Binding<BlockIrq<49>, 41, CORE>` |
| `adc` と同じコアの `wait_timer` | `rp1::AdcParts` が線を所有し、ADC_FIFO ハンドラを生成 |
| raw `adc` | `ADC_FIFO: Binding<BlockIrq<ID>, 52, CORE>` |
| `pio` と同じコアの `wait_timer` | SM token が PIO_0 / PIO_1 の FIFO 待機 capability を持ち、そのコアにハンドラを生成 |
| raw `pio` | `PIO_0: Binding<BlockIrq<66>, 50, CORE>` / `PIO_1: Binding<BlockIrq<66>, 51, CORE>`（`pio` を宣言したコア） |

STATIC: 生成と ELF 検査は `rp1_build::board::irq_routes_for(core)` を共用する。
`custom_pio_handler = true` は宣言したコアの両方の PIO 線をアプリに渡し、両方のハンドラを要求する。
SPI2 / SPI5 は両コアに IRQ を公開する。公開する線の実機根拠と I2C / SPI の出力イネーブルは
[割り込み](interrupts.md)を参照。

`gpio_irq` のピンは通常の `pins.gpioN` と別に割り込み権限を持つ。両コアがそれぞれ `gpio_irq` を宣言すると、
両方にコア番号付きの `IO_BANK0` が入る。IO_BANK0 の割り込み状態・イネーブルはコアごとに分かれている（DOC）。
STATIC: `PinIrq` はそのコアから見たピンの割り込みを操作する。`enable(Event)` / `disable(Event)`（`Event` はレベル 2 種とエッジ 2 種）、
`is_pending()`、`clear()`（ラッチしたエッジを消す）、`force()` / `unforce()` / `is_forced()` を持つ。
コンストラクターは unsafe で、生成コードだけが呼ぶ。ピンの設定（`into_input` など）は GPIOn_CTRL を書き直してイベントのマスクを消すので、
`enable` より前に済ませる。

### 1.3.2 アラームと SysTick の割当

STATIC（2026-12-02）。TIMER のアラームは 4 本で、`host_irq` があると ALARM3 は使えない。コアの役割を自由にするため、
1 コアが要るアラームは 1 本を基本にする。

| 用途 | 置き場所 |
|---|---|
| 待ちの期限と周期 | そのコアの `wait_timer`（`periodic = "wait_timer"`。[`timer::Periodic`](wait-modes.md#periodic-waits) に `p.wait_timer` を渡す） |
| 割り込みで回す制御の周期 | `periodic = "ALARMn"`（任意、コアごとに 1 本） |
| 監視・backstop・起動中の照合など、アラームを使わない周期 | そのコアの SysTick |
| RP1 → Linux 割り込み | ALARM3（`host_irq`） |

SysTick はコアごとにあり、例外 15。rp1-rt はリセット時に両コアの優先度を 2（SHPR3）にする。`systick = true` を宣言した
コアだけ、ベクタが `#[interrupt(procN)] fn SysTick()` を指す。宣言したのにハンドラが無いとリンクで失敗する。宣言しない
コアのベクタは既定の例外ハンドラのまま。`SysTick::start(&clocks, period)` は clk_sys の整数サイクル（2〜2^24。200 MHz で
最長 83.886 ms）の周期を受け付け、それ以外は `Error::Period`。

ビルドエラーになる割当（`rp1-build` の試験表）:

| 宣言 | エラー |
|---|---|
| 同じアラームを `timer` / `wait_timer` / `periodic` の 2 か所以上（同じコアでも、両コアでも） | E3 |
| `periodic` と `wait_timer` が同じアラーム | E3（待ちのアラームに載せるなら `periodic = "wait_timer"`） |
| `periodic = "wait_timer"` で `wait_timer` が無い | E5 |
| どちらかのコアが `host_irq` で、`periodic = "ALARM3"` | E3 |
| `periodic` が `ALARM0`..`ALARM3` でも `"wait_timer"` でもない | unknown or unsupported peripheral / E0 |
| `systick` が bool でない | E0 |

コンパイルエラー（trybuild）: `systick` を宣言しないコアの `fn SysTick()`、同じコアの 2 個目の `fn SysTick()`、
宣言しないコアでの `p.systick`。

`log` 用 UART0 の線は渡さない。`host_irq = true` でも `TIMER_3` は渡さず、ALARM3 は両コアの `timer` 宣言から予約する。
IRQ53（PCIE_OUT）と IRQ57（PROC_MISC）は proc0 のシステムサービス用で、利用者の resources には入らない。
IRQ59（CLOCKS_DEFAULT）など、それ以外のシステム線も渡さない。

STATIC: `cargo rp1 check` と `cargo rp1 build` は、両コアの外部ベクタの Thumb ビット・アドレス範囲を検査し、
既定ハンドラ以外の線を note の OWNERSHIP と照合する。宣言で所有しない線や対応表に無い線にハンドラを置くとビルドエラーになる。
IRQ53/57 はプラットフォーム専用。`#[interrupt(procN)]` は同じコア・線に 1 個。
`gpio_irq` にはそのコアの `fn IO_BANK0()` が必要で、定義がなければリンク時に失敗する。
GPIO と link を共有すると、生成ディスパッチャがドアベルを ack して起床を通知し、
pending の GPIO があればアプリハンドラを呼ぶ。`custom_doorbell_handler = true` は
データ用ドアベルをアプリが処理する場合に指定する。その場合は最初に
`doorbell.ack_and_signal()` を呼ぶ。force が pending の場合だけ link の wake を記録する。

STATIC: UART0–4、SPI0/1/2/3/5、I2C0–3 は同じコアの `wait_timer` で
インスタンスの IRQ ハンドラを生成し、初期化後に `blocking(&mut p.wait_timer)` を使う。
`custom_uart1_handler = true` などで raw IRQ を選べる。そのコアに対応する
`#[interrupt(procN)] fn UART1()` などが必要になる。
UART0 ドライバを使う宣言では `log` を省く。SPI2 を使う宣言では `linux.keep` から UART1 を外す。

### 1.3.3 SCMI の担当コア

STATIC。`services.scmi` で Linux の SCMI クロック要求を処理するコアを選ぶ。計数像での測定値と制御ループの
配置・優先度の選び方は [SCMI の処理時間と占有](interrupts.md#scmi-の処理時間と占有) を参照。

```toml
[package.metadata.rp1.services]
scmi = { core = "proc1", priority = 6 }

[package.metadata.rp1.proc0]
wait_timer = "ALARM1"                     # core = "proc1" では必須: proc0 の start が proc1 の準備完了をこれで待つ

[package.metadata.rp1.proc1]
wait_timer = "ALARM2"                     # core = "proc1" では必須: proc1 の起動が proc0 を待つ時間をこれで区切る
```

| 宣言 | 処理するもの | 生成されるもの |
|---|---|---|
| 省略、または `core = "proc0"` | proc0 の IRQ57 が SCMI サーバー（従来どおり） | proc0 の IRQ57 ベクタ = rp1-hal のサーバー `__rp1_p0_PROC_MISC`（共有 SRAM の常駐部、従来と同じコード）。`platform: Token<Proc0>`、`prepared.start()` |
| `core = "proc1"` | proc1 の IO_BANK1 線（1）がサーバー。proc0 の IRQ57 は要求ごとに IO_BANK1 `PROC1_INTF` bit 0 を force する中継 | 生成コードが中継 `__rp1_scmi_relay`（常駐 ISRAM、両コアが読み込む）と proc1 のサーバー `__rp1_scmi_proc1_server`（常駐）を定義し、生成した linker script が IRQ57 と proc1 の IO_BANK1 をそれらに結ぶ（script の代入が rp1-hal の定義より優先し、使われない proc0 のサーバーはリンクされない）。`platform: Token<Proc1>`、`prepared.start(launched, &mut p.wait_timer)`、proc1 の `p.scmi: Result<Scmi<Proc1>, ScmiNotReady>`。proc1 のスタックにもプラットフォーム分 768 B を足す |

- `priority` はサーバーの線と（proc1 が処理するときは）proc0 の中継の優先度。6 か 7。どちらでも 0〜5 の線が割り込める。
  `Scmi::deferred` と統計の読み出しが使うマスク（`__with_scmi_masked`）は優先度 6〜7 を止めるので、7 を選ぶと
  その区間はそのコアの優先度 6 のアプリ線も待たせる。
- proc1 のサーバーは proc1 の `main` の前（生成した `Proc1Resources::new` の中）で始まる。proc0 の `prepare` が
  エンドポイントを quiesce するまで WFE で待ち（proc1 の `wait_timer` で最大 `SCMI_QUIESCE_WAIT_US` = 1 s）、
  線を検査する。線は**無効のまま**、共有 TIMER の時刻を付けて ready を公開する。
  proc0 の `start` だけが、その起動回（epoch）について一度だけ決める（`rp1_hal::scmi` の `decide`）: proc1 が
  `start` の期限（入ってから 10 ms）までに ready を出し、proc0 がその期限までに ready を読み、かつ決める時点が
  その ready から `SCMI_DECIDE_US` = 10 ms 以内なら Go、それ以外は Abort。期限後に初めて見えた ready は、時刻が
  期限内でも Go にしない。語の読みと TIMER の読みから決定の store と DSB、SEV まで PRIMASK で割り込みを止める。
  proc1 は決定を ready + 10 ms + 1 ms まで待ち、最後にもう一度読む。待ちのアラームが使えないときは、その時刻まで
  決定の語を読み続け、Go か Abort が見えたらすぐ進む。Go を受けると channel を消してサーバーを入れ、
  Serving を公開して線を有効にする。DSB で ISER 書き込みを完了してから、同じ epoch の armed を公開し、DSB、SEV で通知する。
  proc0 は決定時の TIMER 値から `SCMI_ARM_US` = 3 ms 未満で armed を確認してからリンクの立ち上げを始める（STATIC）。
  期限内かどうかは、待ちの中で語を読んだ直後の TIMER で決める。待ちがアラームの後始末や割り込みで期限後に
  戻っても、期限前の読みは有効（proc1 の quiesce の待ちも同じ）。
  proc1 の起動は最初の待ちで線を有効にする前に、自分の `wait_timer` の TIMER `INTF` bit を読む。立っていれば
  その線は有効にした時から入り続け、期限を判定できないので、`Err(ScmiNotReady::Wait(AlarmUnavailable))` を返す
  （force が残る経路は実機未確認、HYP）。proc0 も最初の待ちの前に自分の `wait_timer` の `INTF` を読み、
  立っていれば Abort を公開して（proc1 はすぐ終わる）`Err(ScmiNotReady::Wait(AlarmUnavailable))` を返す
  （IRQ に入り続けて止まらない。HYP）。
  期限切れは `ScmiNotReady::ArmTimeout` で、LTSSM と中継は無効のまま。Go は有効なので proc1 が後から線を有効にできるが、
  Linux から要求は届かない。起動成功後に proc1 が停止して処理不能になれば、Linux は SCMI のタイムアウトを受ける。
  proc0 の役割は中継。3 ms は Go の可視化 1 ms と完了 2 ms の見積もり（HYP、実機未確認）。
  proc0 の `prepare` 失敗と、決定前の panic・fault
  （rp1-rt の既定のハンドラ、生成した park 経路）は Abort を公開し、proc1 はすぐ `Err(ScmiNotReady::Platform)`
  で `main` に入る。通知できない止まり方（HardFault、スタック・PC の fault、`status::stop`、独自の panic
  ハンドラ、ハング）では、proc1 は自分の期限で `Err(ScmiNotReady::Timeout)` になる（待ち続けない）。
  proc1 を `prepare` の前に launch するなら、`prepare` は 1 s 以内に終え、`start` は `prepare` のすぐ後に呼ぶ。
  前提（HYP、実機未確認）: 両コアが同じ TIMER を読む。proc0 の TIMER 読み〜store〜DSB が 1 ms 以内に proc1 から
  見える。PRIMASK 中にこれを遅らせうるのは NMI と HardFault だけで、RP1 では NMI 源の記載が無く（ベクタは既定
  ハンドラ）、どちらもコアを止めるだけ。有効な epoch は 0 にならない（`rp1_proto::status::next_epoch`）ので、
  像の読み込みでゼロの語はどの起動回にも一致しない。
- `start(launched, ..)` は proc1 を `launch` した証明（`rp1_rt::Launched`）を取るので、proc1 を起動せずに
  `start` を呼ぶ像はコンパイルできない。`launch` は `prepare` の前でも後でもよい。
- 同じ起動回（epoch）の中で proc1 のサーバーがもう一度始まる場合（proc1 のアプリだけの再ロード。未実装）、
  channel はそのまま残すが、票と計数は 0 から始め、Serving（要求数 0）を公開し直す。再ロードではこれらを
  残す必要がある（未実装）。
- proc1 が処理するとき、proc1 の線に入って channel が FREE（重複）だった回も空入場と同じく数え、16 回続くと
  サーバーは自分の線を止めて Quarantined を公開する。下がらない force で proc1 が SCMI の優先度に居続けない
  ため。proc0 が処理するときの IRQ57 は従来どおり重複で連続数を 0 に戻す。
- NOTE の PLATFORM レコード（§2.2）に担当コア・優先度・中継線を記録し、`cargo rp1 check` は
  `STATIC: services scmi=proc1 declared_priority=6 relay=io_bank1.0` を印字して、ベクタが宣言と合うかを検査する。

ビルドエラーになる宣言（`rp1-build` の試験表 `scmi_serving_core_and_its_refusals`、コンパイルエラーは
`scmi_serving_core_is_wired_by_the_generated_code`）:

| 宣言・コード | エラー |
|---|---|
| `priority` が 6・7 以外 | E0 |
| `core` が `"proc0"`・`"proc1"` 以外 | E0（宣言を読む時点で拒否） |
| `core = "proc1"` で `proc0.wait_timer` が無い | E5 |
| `core = "proc1"` で `proc1.wait_timer` が無い | E5 |
| `services.platform` が `"proc0"` 以外 | E4（`"proc1"`）/ E0 |
| `core = "proc1"` で proc1 のスタックがマージン込みで 8 KiB を超える | stack のエラー |
| 中継線（IO_BANK1 の bit 0 = GPIO28）の資源: GPIO28〜33 は Linux のボード線で、bank 1 に `gpio_irq` は無い | E4 |
| `core = "proc1"` と `[safety]`（この版では未対応。[safety.md](safety.md) §2） | E7 |
| `core = "proc1"` で `#[entry(proc1)]` が無い | コンパイルエラー（`services.scmi core = "proc1" needs #[entry(proc1)]`） |
| `core = "proc1"` で `start()`（`launched` なし） | コンパイルエラー（引数の数） |
| proc1 の `#[interrupt(proc1)] fn IO_BANK1()` | コンパイルエラー（宣言していない線）。proc0 の `PROC_MISC` は従来どおり予約 |
| `core = "proc0"` の像で proc1 の `p.scmi`、`sys.scmi.relays()` | コンパイルエラー（無いフィールド・メソッド） |
| ベクタが PLATFORM と合わない（IRQ57 が中継／サーバーの取り違え、proc1 の IO_BANK1 にサーバーが無い） | `cargo rp1 check` のエラー |

### 1.4 ビルド時のエラー（build.rs が止める）

| # | 条件 | メッセージの例 |
|---|---|---|
| E0 | `schema` が未知、知らないキー・インスタンス、形式違反 | `unknown key 'uart9' in proc1 (instances: uart0, .., adc)` |
| E1 | 同じピンを 2 回（コア間、機能と `gpio`、log と機能、`linux.keep` と RP1） | `GPIO 10 is claimed by both proc1.spi0.mosi and proc0.gpio` |
| E2 | ピンがその信号を出せない・bank 0 にピンが無い | `proc0.uart2.tx = 6: GPIO6 is UART2_CTS (alt2), not UART2_TX; UART2_TX is on GPIO4` / `SPI6 has no bank-0 pins` |
| E3 | 同じインスタンスを 2 回（proc0 と proc1、log と core、RP1 と `linux.keep`）、`host_irq` を両コアで | `I2C1 is declared by both proc0 and proc1` |
| E4 | ボードが Linux に要るピン・ブロック、未対応のインスタンス | `GPIO 32 is board line ETH_RST_N, owned by Linux on rpi-cm5` / `GPIO 0 is kept for Linux (uart1.tx) by board rpi-cm5` / `ETH is required by Linux on rpi-cm5` / `SPI4 is slave-only` / `proc0.uart2.cts: UART flow control is not supported yet` |
| E5 | 必須信号の欠落、`gpio_irq` が `gpio` に無い | `proc1.spi0 needs sck, mosi, miso` / `gpio_irq 27 is not in proc1.gpio` |
| E6 | 環境変数 `RP1_BOARD_DTB` があり、その DTB（config.txt の overlay を当てたもの）で起動時に無効化・拒否が起きる | `RP1_BOARD_DTB <file>: rp1boot would disable 1 Linux node(s) ...`（gpiomem 方針だけなら警告） |
| — | `log` があるのに UART0 が RP1 の所有になれない | `log sink uart0 requires UART0 to be owned by RP1` |
| — | `clock.authority = "linux"`（宣言を読む時点で拒否。値は `"rp1"` だけ） | `clock.authority = "linux" is not supported: the rpi-cm5 board DTB routes RP1's clocks through SCMI, which RP1 serves; use "rp1"` |
| — | ring の `notify = "irq"` で、宣言した core が `host_irq = true` を持たない（RP1 → Linux の割り込みは生産側のコアが鳴らす） | `notify=irq on ring events requires proc1.host_irq = true (the producing core raises rp1:irq)` |
| — | linux-to-rp1 の ring の `notify = "irq"` で、宣言した core が `doorbell` を持たない（Linux は読み手のコアのドアベルを鳴らす） | `notify=irq on ring down requires proc1.doorbell (Linux raises the reading core's doorbell)` |
| E1 | `doorbell` のピンを `gpio`・`gpio_irq`・もう一方のコアの `doorbell` にも書く | `GPIO 27 is claimed by both proc1.gpio and proc1.doorbell` |
| E0 | shm の `kind`・`core`・`direction`・`notify`・`overflow`・`placement`・`writer`・`linux_map`、`services.scmi.core`、`timer`・`wait_timer`・`periodic` のアラーム名、`link_page`、`safety` の `monitor`・`owner`・`kind`・`safe`・`drive`・`slew`・`pull` が取れる値以外（宣言を読む時点で拒否。値は文字列だけ） | ``unknown variant `doorbell`, expected `poll` or `irq` `` / ``proc1.timer: unknown variant `ALARM9`, expected one of `ALARM0`, `ALARM1`, `ALARM2`, `ALARM3` `` |
| E0 | `stack.proc0` / `stack.proc1` がバイト数（`"2048"`）か KiB（`"4KiB"`）の文字列でない（宣言を読む時点で拒否） | `invalid stack size "4 KiB", expected bytes such as "2048" or KiB such as "4KiB"` |
| — | shm の名前が重複・形式違反、depth が 2 の冪でない、kind と項目が合わない | `shm 'ctl': 'direction' is only valid for kind = "ring"` |
| — | Linux → RP1 のリングが共有 SRAM の予算を超える | `shm 'cmds': linux-to-rp1 ring needs 8.0 KiB of shared SRAM, 2.5 KiB left` |
| — | 型が存在しない、`Message` を実装していない | rustc のエラー（生成コードがその型を参照するため） |
| E7 | `[safety]` の規則（[safety.md](safety.md) §2）: EN が gpio でない、`kind = "pio"`（S2 まで）、owner の所有でないピン、PWM channel を運べる別のピン、重複、`gpio_irq` のピン、`systick = true`、`services.scmi` の `core = "proc1"`（この版）、`progress_ms` / `prepare_ms` / `lease_ms` の範囲、`lease_ms` と監視の core の `shm`、`progress` の源、EN の他に 5 本以上の出力 | `safety.outputs[1]: GPIO 7 (gpio) is not owned by the owner proc1` / `proc1.systick: the safety monitor and backstop use both cores' SysTick` |

E1〜E5 と E7 は `rp1-build` の単体試験で 1 件ずつ固定している（STATIC）。config.txt の `dtoverlay=` はビルドから見えないので、
Linux 側の衝突は `cargo rp1 check --dtb`（E6 と同じ予測、[build.md](build.md)）か、起動時の rp1boot（§3.2）で扱う。

### 1.5 生成されるもの（`OUT_DIR/rp1.rs`）

例えば、次の宣言から生成する（STATIC、コンストラクターと note は省略）。

```toml
[package.metadata.rp1]
[package.metadata.rp1.proc1]
gpio = [27]
gpio_irq = [27]
timer = ["ALARM1"]
spi0 = { sck = 11, mosi = 10, miso = 9 }
```

```rust
pub mod rp1 {
    pub struct Proc1Pins {
        pub gpio27: ::rp1_hal::gpio::Pin<27>,
    }
    #[allow(non_snake_case)]
    pub struct Proc1Irq {
        pub IO_BANK0: Binding<Bank0Irq, 0, 1>,
        pub SPI0: Binding<BlockIrq<16>, 19, 1>,
        pub TIMER_1: Binding<AlarmIrq<1>, 27, 1>,
        pub gpio27: ::rp1_hal::gpio::PinIrq<27, 1>,
    }
    #[allow(non_snake_case)]
    pub struct Proc1Resources {
        pub pins: Proc1Pins,
        pub irq: Proc1Irq,
        pub TIMER_ALARM1: ::rp1_hal::timer::Alarm<1>,
        pub spi0: ::rp1_hal::spi::Parts<0, (Pin<11>, Pin<10>, Pin<9>)>,
    }
}
```

`#[entry(proc0)]` / `#[entry(proc1)]` は、対応する `rp1::ProcNResources` を受け取る。
`Proc0Resources` だけが `proc1: rp1_rt::Proc1Launcher` と、`clock.authority = "rp1"` のときの
`platform: rp1_hal::platform::Token<C>`（`C` は SCMI の担当コア `rp1_rt::Proc0` / `rp1_rt::Proc1`、§1.3.3）を持つ。
`services.scmi.core = "proc1"` のときだけ `Proc1Resources` に `scmi` が入る。宣言が空でも `ProcNIrq` と `irq` フィールドは生成する。
`host_irq = true` のコアには `host_irq: rp1_link::notify::VectorOwner` が、`doorbell = N` のコアには
`doorbell: rp1::DoorbellK`（`rp1_link::notify::Doorbell<N, K>` の別名）と `p.irq.IO_BANK0` が入る。
`host_irq` を持つコアは `rp1_link::notify::TerminalRelay::new(host_irq)` を作り、service loop の各反復で
端点を処理した後、眠るかどうかを決める前に `relay(|error| ..)` を呼んで、両コアの終端状態を Linux に中継する
（起動後の最初の反復でも、`Progress::More` を返した反復でも呼ぶ。protocol.md §3）。`wait_for_event` は全端点が
`Progress::Idle` のときだけ呼ぶ。完全な例は `examples/dual-core/src/main.rs` の `serve`。
`p.link.try_open()` が作る端点の型は `notify` で決まる（protocol.md §3）。
`platform` は生成される `rp1::platform::prepare(&mut core, p.platform)` に渡す。これがクロック・Linux 側ブロック・
宣言した log を立ち上げて PCIe エンドポイントを止めた状態（quiesce）にし、`Prepared<C>` を返す。続く `Prepared::start()`
（proc1 が処理するときは `start(launched, &mut p.wait_timer)`）が SCMI サーバー（または中継）と PCIe エンドポイントを
立ち上げ（`rp1_hal::platform`）、`System<C>`（`clocks`、`pcie`、`scmi`、`report`）を返す。

## 2. `.note.rp1` の形式

ELF の note（`SHT_NOTE`、非ロード）。namesz = 4、name = `"RP1\0"`、type は `0x52503104`。
type と descriptor version を照合する。
すべてリトルエンディアン。desc は 4 バイト境界。

### 2.1 ヘッダー（32 バイト）

| オフセット | 型 | 内容 |
|---|---|---|
| 0 | `[u8; 8]` | `"RP1NOTE\0"` |
| 8 | `u16` | descriptor version = 0x0204 |
| 10 | `u16` | ヘッダー長 = 32 |
| 12 | `u32` | desc 全体の長さ |
| 16 | `u32` | flags（予約、0） |
| 20 | `u32` | CRC32（ヘッダーの後ろからの全レコード） |
| 24 | `u32` | 固定値 = 1（読み手は 1 以外を拒否。manifest の schema とは無関係） |
| 28 | `u32` | 予約 0 |

### 2.2 レコード（TLV）

```
u16 type | u16 flags | u32 len | value[len] | 0 埋めで 4 バイト境界
flags bit0 = critical: 読み手が知らない type なら拒否する。0 なら読み飛ばす。
```

| type | critical | 名前 | 中身 |
|---|---|---|---|
| 0x0001 | 1 | FIRMWARE | 名前（文字列）、版（文字列）、ソースの git ハッシュ 20 B、宣言の SHA-256 32 B |
| 0x0002 | 1 | ENTRY | proc0 の entry / 初期 MSP / ベクタ表、イメージの最小・最大アドレス |
| 0x0010 | 1 | OWNERSHIP | 件数 u32 + `{ kind u8, owner u8, id u16 }` の列。kind: 1 ピン / 2 ブロック / 3 アラーム / 4 バンク電圧 / 5 システム / 6 GPIO 割り込みバンク（id = 0。`gpio_irq` が空でないコア、`doorbell` を宣言したコア、`startup_doorbell` があるときの proc0 と `host_irq` のコアに付く）。owner: 1 proc0 / 2 proc1 / 3 RP1 システム |
| 0x0011 | 1 | CLOCK | authority u8（1 rp1 / 2 linux）、clk_sys_hz u32 |
| 0x0012 | 0 | LOG | sink u8（1 uart0）、baudrate u32 |
| 0x0013 | 1 | BOOT | 32 B + 32 B の予約（`rp1-build` は 0 を書く = 束縛なし）、カーネルのファイル名（文字列。`rp1-build` は固定で `linux_2712.img`）。ローダーは形式だけ検査する |
| 0x0020 | 1 | SHM_AREA | 24 bytes: DDR 合計サイズ u32（1 MiB 単位、1..16 MiB）、領域境界 u32（65536）、SRAM ハンドオフアドレス u32、SRAM 使用末尾 u16、予約 0 u16、DDR CPU 物理アドレス u64（STATIC: rpi-cm5 は 0x22000000）。旧 14-byte 形式は拒否 |
| 0x0021 | 1 | SHM_REGION | 1 件 1 レコード: kind u8、direction u8、core u8、notify u8、linux_map u8、writer u8、overflow u8（1 reject / 2 overwrite）、placement u8（1 reader-local。他の値は拒否）、DDR オフセット/長さ u32×2、SRAM オフセット/長さ u16×2、要素長 u32、depth u32、型 ID u64、予約 8 B（0。読み手は見ない）、名前（u8 長さ + UTF-8、byte 44 から）、型名（同） |
| 0x0022 | 0 | LINK | 36 B。先頭は版 2、予約 0、状態語オフセット u16 = 0x40。続く各コアの 16 B は心拍周期 ms u16、host vector u8（なし 0、owner のみ 29）、経路種別 u8、IRQ u8、bit u8、予約 0 u16、BAR オフセット u32、SET オフセット u32 |
| 0x0023 | 0 | RPC | 論理名（u8 長さ + UTF-8）。RPC ごとに 1 件。対応する `-dn` と `-up` は SHM_REGION |
| 0x0024 | 1 | LINK_WAKE | 16 B（§2.4）。LINK が必要 |
| 0x0030 | 0 | PLATFORM | 必須 12 B。先頭 8 Bは各 u8 で、基盤コア 0、SCMI コア 0/1、優先度 6/7、中継種別（SCMI コアと同値、1 は IO_BANK1）、bit 0、予約 0、両コアの待機 alarm（proc1 が担当なら異なる 0..3、それ以外は両方 0xff）。末尾は予約 0 u32 |
| 0x0031 | 0 | SAFETY | 必須 12 B。安全出力の常駐検査を行うか u8（0/1）、監視コア u8 = 0xff、予約 u16 = 0、lease_ms と period_us は各 u32 = 0。`lease_ms` を宣言した時（lease の形）: 常駐検査 1、監視コア 0/1、予約 0、lease_ms 7〜10,000、period_us は 250 の倍数で 1,750〜83,750 かつ 4 × period_us ≤ 1,000 × lease_ms。LINK_WAKE と SHM_REGION が必要で、監視コアの SHM_REGION は拒否する。混ざった形と範囲外は拒否する。lease を知らない読み手（この形より前の layout 2）は note 全体を拒否する |
| 0x003f | 0 | LAB | lab のみ。開始 u16 = 0x3ec0、長さ u16 = 0x40 |

**STATIC（wire 4 layout 2）。** 宣言 schema は 4。NOTE、DT の `rp1,abi`、状態語、LINK_WAKE、DDR ヘッダーの版は
`(layout << 8) | 4`。凍結版用の layout 0 や他の版は拒否する。`cargo rp1 check --require-note-version 0x204` で指定する。
旧 0x25〜0x27 は拒否する。LINK、LINK_WAKE、PLATFORM、SAFETY、LAB は各 1 件まで。

LINK の経路 0 は経路の各値が 0。経路 1 は IO_BANK0、IRQ 0、bit 0..27、BAR1 内 0xd0000、
SET は proc0 が 0x2108、proc1 が 0x2114。未知の経路が必要な操作は `Unsupported`。
起動ピンは proc0 専用で各経路のピンと異なる。経路 1 か起動ピンがあるときだけ
`rp1:doorbell`（0x1f000d0000、16 KiB）を生成し、各ピンを予約する。最終 DTB でも照合する。

SHM_REGION は展開後 32 件まで。DDR は 64 KiB からレコード順に隙間なく並べる。
SRAM が空ならオフセット 0。空でなければ 0x200 以上で 64 B 境界、SCMI の [0x17c0, 0x18c0) を避け、
末尾は 0x3f00 以下（LAB ありなら 0x3ec0 以下）。SHM_AREA の SRAM 末尾は空でない領域の最大末尾（なければ 0x200）。

- 文字列は `u8 長さ + UTF-8`（最大 255）。
- id（ピン番号、ブロック番号）の割り当ては `rp1-proto` の enum が正本。番号は一度決めたら変えない。
- 型 ID: `#[derive(Message)]` が「明示名（省略時はモジュールパスを含む型名）・サイズ・各フィールドのオフセットと型」から計算する 64 bit のハッシュ。
  Linux 側の `fw.channel::<Cmd, Reply>("ctl")` はこれを note と照合し、違えば開けない。
- note に含めないもの: イメージのハッシュ（ローダーが自分で計算する）、Linux DT のノード名（ビルド時にボード表から overlay に焼き込む）。
- 宣言の SHA-256 は、正規化した宣言を TOML にシリアライズした結果から計算する。
- OWNERSHIP はコアごとにピン番号の昇順、タイマーの宣言順、インスタンス名の昇順で記録する。
- `gpio_irq` が空でないコアには OWNERSHIP の kind 6 の項目が加わる。旧版の note パーサーは kind 6 を拒否するため、ツールとファームを同じ版でビルドする。
- `cargo-rp1` は SAFETY レコードの無い像を拒否するため、`cargo-rp1` と `rp1-build` は同じ rp1-hal の revision から使う（example の template は両方を 1 つの HAL pin に揃えている）。

### 2.3 読み手の動き

| 読み手 | 使うレコード | 失敗時 |
|---|---|---|
| ローダー | ENTRY、SHM_AREA（ハンドオフ）、OWNERSHIP（当てた後の DTB の検査、§3.2）。overlay 本体は `.rp1.dtbo` | 知らない critical レコード・CRC 不一致・DTB の印（§3.2）と不一致 → RP1 を起動せず停止（ログに理由） |
| Linux 側 `rp1-linux` | overlay が載せたコピー（`/rp1-firmware` ノードの `rp1,note` プロパティ）の SHM_*、LINK、RPC、FIRMWARE | 型 ID 不一致・名前が無い → `Err` |
| `cargo rp1 check --dtb` | OWNERSHIP、LOG、SHM_AREA/SHM_REGION、note 全体 | ローダーと同じコード（`rp1_dt::check::enforce`）で起動時の結果を予測して表示する（STATIC）。ローダーが停止する場合（保護ノード、`on_conflict = "refuse"`、DT の不備）は失敗。衝突によるノードの無効化は既定で失敗、`--allow-boot-disable` で警告。gpiomem 方針だけの無効化は表示だけ。予測が起動時と一致するのは、渡した DTB がファームの渡す DTB と同じときだけ（[build.md](build.md) §3）。衝突として数えるもの（§3.2 手順 3）: 有効なノードの `pinctrl-N` が `rp1_gpio` 配下のグループで RP1 所有ピンを設定、所有ブロックのノード（`rp1_uartN` 等）が有効・ラベルが無い、authority=rp1 なのに `rp1_clocks` が有効、`rp1-shm` 予約が SHM_AREA と違う・他の予約や `/memreserve/` と重なる、`rp1:<name>` の UIO が領域と違う、`/rp1-firmware rp1,note` が ELF の note と違う、有効な gpio-hog・`gpio(s)`/`*-gpio(s)` の利用者が `gpio-reserved-ranges` の線を使う、`/openamp-address-space`（旧 PoC の基準 DT の OpenAMP remoteproc）が有効 |

### 2.4 Link wake

**STATIC.** `[package.metadata.rp1]` の schema は 4（省略可）。SHM が無い
ファームは `LINK_WAKE` を持たない NOTE を生成し、`host_irq`、
`startup_doorbell`、`rp1-rt` の `link-wake` feature は不要。
SHM のリングは `notify = "irq"` が既定。
各リングをポーリングする場合は `notify = "poll"` を指定する。

IRQ リンクは `LINK`、`SHM_AREA`、critical `LINK_WAKE`（type `0x0024`、flags 1）を
持つ。vector owner の `host_irq = true`、`startup_doorbell`、proc0 の `wait_timer` と
`rp1-rt` の `link-wake` feature を指定する。起動時の mailbox のゼロ化は宣言から生成される
リンク設定で決まる（STATIC）。
ローダーは有効な `rp1:irq` が RP1 MSI-X vector 29 の edge であることを照合する。

`gpio_irq` とリンクのドアベルは proc0 と vector owner のどちらでも `IO_BANK0` を
共有できる。宣言した GPIO は `#[rp1_rt::interrupt(procN)] fn IO_BANK0()` で処理する。
生成ディスパッチャは起動とデータの force を処理してから、アプリ側の割り込み要因が
pending のときだけそのハンドラを呼ぶ。`custom_doorbell_handler = true` はデータ用
`doorbell` の処理をアプリに渡す。ハンドラは `doorbell.ack_and_signal()` を呼ぶ。
起動 force は生成ディスパッチャが処理する。ドアベル専用の生成線は優先度 5。
アプリハンドラと共用する生成線は 2–5 に設定でき、優先度は起動と link open の前後で
保持される。[優先度とディスパッチの上限](interrupts.md#優先度)を参照。

| Byte offset | Type | `LINK_WAKE` value (16 B) |
|---|---|---|
| 0 | `u16` | wake ABI = 0x0204 |
| 2 | `u16` | mailbox start = `0xc0` |
| 4 | `u16` | mailbox length = 64 |
| 6 | `u8` | vector owner（0 = proc0、1 = proc1） |
| 7 | `u8` | proc0 startup doorbell pin（0..27、無しは `0xff`） |
| 8 | `u32` | required caps |
| 12 | `u32` | offered caps |

capability の bit 0 / 1 / 2 / 3 は `LATCHED_WAKE` / `STARTUP_WAKE` /
`CREDIT_WAKE` / `RPC_REPLY_WAKE`。共有メモリを使うファームは
`startup_doorbell = 26` のように未使用ピンを宣言し、proc0 に `wait_timer` を割り当てる。
startup pin は force 専用で、pad は操作しない。この profile は bit 0、1、3 を提供し、
bit 0 と 1 を必須とする。credit を使うリングがある場合は bit 2 も提供し必須とする。`rp1-to-linux` の `notify = "irq"` を使う
ring は vector owner が担当する。別コアの通知は owner への引渡しが要る。
SRAM の宣言領域は `0x200` から。ticket の手順は
[通信規約 §3.3](protocol.md#33-ring-と-ticket)、mailbox と DDR header は [通信規約 §4](protocol.md#4-セッション) を参照。

## 3. Linux 用 DT overlay（`rp1-app.dtbo`）

Linux 側の調整はすべてビルド時に overlay として作る。ローダーは DT を書き換えない。

### 3.1 中身（宣言とボード表から生成）

| 断片 | 内容 | 元になる宣言 |
|---|---|---|
| 周辺・ピン | RP1 が持つ周辺のノードを `status = "disabled"`。RP1 のピンを GPIO コントローラーの `gpio-reserved-ranges` に入れ、libgpiod から要求できなくする | OWNERSHIP |
| クロック | clk-rp1 を無効化し、`/firmware/scmi`（`arm,scmi`、`mboxes = <&rp1_mbox 0>`、shmem は `&sram` 配下の `scmi@d7c0`）を足し、`rp1_uart0..5` の `clocks` を SCMI の uart(1)/uart_apb(0) に付け替える。同じ mailbox ch0 を使う標準の RP1 ファームのクライアント（`rp1_firmware`、`rp1_fw_shmem`）と、標準ファームを要する `rp1_pio` を無効化。`rp1_adc`/`rp1_eth`/`rp1_dma` などのクロックも SCMI に付け替える。`pcie2` に `brcm,tperst-clk-ms = <20>`（Linux が PERST を refclk を出したまま 20 ms 保持してから RP1 の endpoint を離す。保持なしの cold boot 2 回で RP1 の BAR が割り当たらず、保持ありでは割り当たった。HW 2026-10-08、旧ファーム、回数は少なく原因は切り分けていない。rp1-hal で保持なしは未試験） | CLOCK（authority = rp1 のときだけ） |
| 予約ピンの利用者（ボード表） | GPIO 28..53 は Linux 用のため、RP1 の所有ピンとして予約しない | ボード表（rpi-cm5） |
| ログ | UART0 のノードを `disabled` | LOG |
| 共有メモリ | `reserved-memory`（no-map、連続）1 つと、shm ごとの `generic-uio` ノード（名前 `rp1:<name>`、領域）。IRQ は別の `rp1:irq` ノード（宣言時） | SHM_* |
| Linux 向けの note のコピー | `/rp1-firmware { rp1,note = [note のバイト列]; }` | note 全体（OWNERSHIP を含む） |

- 外部参照はボード表が持つラベル（Raspberry Pi の DTB が持つ `__symbols__`）で書く。overlay は `-@` 付きでコンパイルする。
- 共有メモリの物理アドレスはビルド時に決める（ボード表の固定領域。現行の `rp1-ddr-scratch@21000000` と同じやり方）。
  これでローダーが確保・計算する必要がなくなる。
- **基準は標準 DTB**（2026-10-29、HW）: ファームが読む `bcm2712-rpi-cm5l-cm5io.dtb`（+ `bcm2712d0.dtbo`、config.txt の
  `dtoverlay=uart1-pi5`）にそのまま当てる。`device_tree=` は使わない。
- ホストで検証できる: `cargo rp1 check <elf> --dtb <file>` で指定した DTB に当て、参照の解決と衝突を確認する。

### 3.2 適用（ローダー）と検査

overlay は ELF の `.rp1.dtbo` セクション（非ロード）に入れ、ローダーが当てる（2026-10-23 変更。前案は VPU ファームの `dtoverlay=` で当て、
ローダーは照合だけだった）。理由:

- ELF と overlay が 1 つのファイルなので、組の食い違いが起きない（ハッシュ照合が不要）。
- ローダーは VPU ファームの後に動くので、最後に当てる側になる。`enable_uart=1` や `dtparam=uart0=on` で有効に戻されても上書きできる。
- config.txt に rp1 用の `dtoverlay=` を書かない。`kernel=` を標準カーネルに戻せば素の Raspberry Pi OS として起動する。

手順:

1. `.note.rp1` を検査する（CRC、知らない critical レコード）。
2. `.rp1.dtbo` を、渡された DTB（ファームの DTB に config.txt の `dtoverlay=` を当てたもの）に最後に当てる。実装は純 Rust の
   `rp1-dt`（`fdtoverlay` と同じ木になることをホストで試験）。参照先のラベルが無い（ボード表とカーネル系列が合わない）場合は停止する。
3. 当てた後の DTB で、RP1 所有のピン・ブロックを使う **Linux 側の有効なノード** を集める（`rp1_dt::check::resolve`）。理由になるもの:
   - `pinctrl-N` が RP1 所有のピンを含む rp1_gpio のグループを参照している（BCM2712 側の pinctrl は対象外）。ピンは `brcm,pins`、
     `pins`、`groups`（pinctrl-rp1 のグループは 1 ピンずつで名前は `gpio0`..`gpio53`）のすべてから読む。`gpioN` でないグループ名は
     確かめられないので拒否する
   - 同じグループの `function`（`uart3`、`i2c1`、`alt0` などの名前）が、RP1 所有ではないピンを RP1 所有インスタンスの信号に
     mux する（関数名とピンから `rp1_pinmux::linux_signal` で信号を引く）。同じ入力を複数のピンに選ぶと周辺は論理 OR を見るので
     （RP1 Peripherals §3.1、DOC）、Linux の別ノードが RP1 の I2C・UART・SPI の入力を乱せる。旧形式の数値 `brcm,function`
     （単一値・ピンごとの配列。Raspberry Pi OS の `spi1-1cs`・`pwm` など）は pinctrl-rp1 の `legacy_fsel_map` と同じ表
     （`rp1_pinmux::linux_legacy_function`）で関数名に直し、`function` と同じに扱う。表に無い値（そのピンに無い ALT、8 以上）は
     確かめられないものとして拒否する。以前は数値を翻訳せず拒否していたが、2026-11-17 の利用者の判断でこの扱いに替えた
   - `*-gpio(s)` が `gpio-reserved-ranges` の線を指す、予約線の `gpio-hog`
   - 割り込みの親が rp1_gpio の `interrupts`（親は Linux の `of_irq_find_parent` と同じ規則: 自分か祖先の `interrupt-parent` の
     先、または `#interrupt-cells` を持つ最も近い祖先）、`interrupts-extended` の rp1_gpio の項目が予約線を使う（pinctrl-rp1 は IRQ の
     割り当て時にそのピンのイベント設定を書き換える）
   - RP1 所有ブロックのノードが enabled のまま（後の overlay が有効に戻した）
   - `/dev/gpiomem0` のノード（`compatible = "raspberrypi,gpiomem"`、reg が RP1 の `0xc0_400d0000`）。`linux.gpiomem = "disable"`
     （既定）で、RP1 がピンを 1 本でも持つか PIO を所有するとき。衝突ではなく方針なので、`check --dtb` は表示だけ
   rp1_gpio を指す指定子は厳格に読み、壊れていればエラーで停止する。他のコントローラ宛ての読めない指定子は読み飛ばす（Linux も
   無視する）。ただし読めない部分に rp1_gpio の phandle 値が現れるときは拒否する。
4. 方針（`/rp1-firmware` の `rp1,on-conflict`、宣言の `linux.on_conflict`）で決める:
   - `"disable"`（既定）: 理由のあるノードを `status = "disabled"` にし、`rp1,loader-disabled`（空）を付け、
     `/rp1-firmware/rp1,loader-disabled` にパスを並べる。UART10 に 1 件ずつ
     `RP1BOOT_LINUX_DISABLED path=<path> label=<label|-> why=<理由>` と、最後に `RP1BOOT_LINUX_DISABLED_COUNT=<n>`（0 件でも）。
   - `"refuse"`: 理由が 1 件でもあれば停止する（gpiomem 方針だけの無効化は refuse でも行う）。
   - どちらでも、次のときは無効化せずに停止する: 保護ノード（ボード表の Linux 必須ブロック、rp1_gpio、rp1 バス、`pcie*`、
     `/reserved-memory` 配下、overlay 自身の rp1-* ノード、`/chosen/stdout-path` の先とそれぞれの祖先）に理由がある、
     コンソール（`stdout-path`）が RP1 所有のブロックを指している、gpiomem 方針以外の無効化候補があるのに `stdout-path` を解決できない、
     `/openamp-address-space` が有効（旧 PoC の基準 DT の OpenAMP remoteproc が RP1 を動かす。overlay はこれを無効化しない）。
   - 停止のときは理由ごとに `RP1BOOT_LINUX_REFUSED why=<理由>` を出し、`FAIL: ... RP1 not started` で止まる（RP1 も Linux も
     起動しない）。DT の不備・不明な方針値・再検査の失敗（エラー）も同じ形で止まる。
   - 無効化の後、元の DTB と比べた検査（予約が減っていない、所有ブロックが disabled、shm の予約）をもう一度行い、残れば停止する。
5. RP1 を起動し、共有メモリの物理アドレス（overlay と note の両方にある）を共有 SRAM のハンドオフ語に書く。
6. DTB を Linux に渡す。Linux からは `/proc/device-tree/rp1-firmware/rp1,loader-disabled` で無効化されたノードが分かる。

起動時は「止める」より「Linux のデバイスを 1 つ減らして印を出す」を既定にしている（2026-10-30 の決定）。config.txt の 1 行で装置が
起動しなくなるのを避けるためで、無効化は RP1 にも Linux の他の部分にも害が無い単調な操作。ビルドする人が見える場面
（`cargo rp1 check --dtb`、`RP1_BOARD_DTB`）では同じ予測で失敗にする（[build.md](build.md)）。

### 3.3 RP1 専用の IO（UART0 など）を Linux から守る範囲

| 経路 | 防げるか | 方法 |
|---|---|---|
| カーネルのドライバが probe する | 防ぐ | ローダーが最後に当てる overlay の `disabled` |
| 別のノードが pinctrl・`*-gpios`・hog・rp1_gpio の割り込みで同じピンを使う | 防ぐ（既定は起動時にそのノードを無効化して印、`refuse` なら停止。HW 2026-10-30） | ローダーの起動時の解決（§3.2） |
| libgpiod などがピンを要求する | 防ぐ（HW 2026-10-30: RP1 所有の GPIO 9/22 の sysfs export は拒否、Linux の GPIO4 は成功） | `gpio-reserved-ranges`（RP1 所有ピンちょうど） |
| 非 root（gpio グループ）が `/dev/gpiomem0` で IO_BANK0/PADS を直接書く | 防ぐ（既定。HW 2026-10-30: `/dev/gpiomem0` が無い） | `linux.gpiomem = "disable"` でローダーが gpiomem@d0000 を無効化。ページ単位の mmap なのでピン単位では守れない。`"keep"` で残せる |
| 共有クロック（clk_uart は UART0〜5 共通）を Linux が変える | 条件付き | `clock.authority = "rp1"` なら RP1 が SCMI で変更を拒否できる。`authority = "linux"` で UART0 を RP1、他の UART を Linux が持つ宣言はビルドエラー |
| 別のノードの pinctrl が、Linux のピンを RP1 所有インスタンスの信号に mux する（`function` 名。STATIC） | 防ぐ（同上） | ローダーの起動時の解決（§3.2） |
| 同上を旧形式の数値 `brcm,function` で行う | 防ぐ（同上。数値は pinctrl-rp1 の `legacy_fsel_map` で関数名に直す。STATIC） | ローダーの起動時の解決（§3.2）。RP1 所有ではないピンだけを使う数値指定は受け入れる。表に無い値はビルド時 `cargo rp1 check` で拒否し、起動時は `on_conflict` に関わらず停止（`RP1BOOT` が Refused） |
| root が `/dev/mem`・`pinctrl` ツールで直接書く、`uio_group` が UIO の `rp1:doorbell`（IO_BANK0 の 16 KiB）を書く | 防がない | DT では不可能（標準カーネルは `STRICT_DEVMEM` 無効）。型や宣言による保護はセキュリティ境界ではない（設計 §1.2） |

同じ考え方は UART0 以外の RP1 専用ブロック（SPI、I2C、PWM など）にも当てはまる。PWM のようにブロック単位で共有されるもの・
クロックを共有するものは、ボード表に「共有している相手」を持たせ、ビルド時に同じ検査をする。

### 3.4 注意



- overlay はノードの削除ができない（無効化と上書きだけ）。必要な調整はこの範囲に収める。
- overlay が参照する RP1 のノード名・ラベルはカーネルの系列で変わりうる（上流カーネルの RP1 ドライバは RP1 のノードを実行時に
  overlay として入れる方式）。ボード表をカーネル系列ごとに持つのは案。参照を解決できなければ手順 2 で停止する。

## 4. 起動一式（成果物）

`cargo rp1 bundle <elf> --kernel <Image[.gz]> --loader rp1boot.img --out <dir>` は起動に必要なファイルを 1 つのディレクトリにまとめて出す。SD でも TFTP でも、この一式をそのまま置く。

```
<dir>/
  config.txt       生成。kernel=rp1boot.img、arm_64bit=1 など固定の行 + --config-extra の行
  cmdline.txt      生成。--cmdline の引数 + rp1.bundle=...
  rp1boot.img      --loader で指定したローダー（指定時のみ）
  rp1.elf          ファーム（.note.rp1、.rp1.dtbo 入り）
  rp1-bundle.img   rp1.elf と --kernel、任意の --initramfs をまとめた束
  manifest.txt     束の id と各ファイルの SHA-256
```

以下は宣言から生成する案（未実装。現在は `boot` を書くとエラー）。

```toml
[package.metadata.rp1.boot]
kernel = "kernel_2712.img"              # 本来の Linux カーネル（config.txt の kernel= はローダーが使う）
initramfs = "initramfs_2712"            # 省略可
config_extra = ["dtparam=audio=off"]    # config.txt に足す行（rp1 の所有物と衝突する行はビルドエラー）
cmdline_extra = "quiet"                 # cmdline.txt に足す引数
```

**一式の照合（実装、STATIC）**: config.txt と cmdline.txt は `cargo rp1 bundle` が ELF の後で作る。cmdline.txt の末尾の
`rp1.bundle=<束の id の先頭 16 桁>` をローダーが束のヘッダーと照合する（loader.md §1）。config.txt の中身は照合せず、
overlay を当てた後の衝突検査（§3.2）で結果を確かめる。

cmdline.txt のハッシュは note に入れられない: 束の id は ELF（note を含む）のハッシュから決まり、cmdline.txt はその id を含む。
BOOT レコードのハッシュ欄は 0（束縛なし）のまま。使う場合の制約（未実装の設計項目）: 対象はトークンを足す前の cmdline とし、
ELF → 束 → 最終 cmdline の順に確定する。

## 5. 決めたいこと（設計 B の論点）

1. 宣言は `Cargo.toml` + 1 行の `build.rs`（案）。build.rs を無くしたい場合は、linker script を固定にして proc-macro だけで型と note を作る方法もある（その場合、共有 SRAM の区画は宣言から変えられない）。
2. ボード表（既定の所有権、Linux 必須のもの、DT ラベル、共有メモリの固定領域）は `rp1-build` に同梱（案）。別 crate にすると build.rs から読みにくい。
3. Linux 側の調整はビルド時に生成する overlay（§3）で行い、ELF に入れてローダーが最後に当てる（2026-10-23 ユーザー指摘で変更）。
4. 番号（ピン・ブロック・型 ID）の安定性: `rp1-proto` の enum を正本にし、v0.x の間も番号は変えない（案）。

## PWM implementation (STATIC; HW results in pwm.md)

Schema 3 accepts `pwm0 = { channel0 = 12, channel1 = 13, channel2 = 18, channel3 = 19 }`
on either core. All output pins are optional; `pwm1 = {}` selects an internal-only PWM1 block.
PWM1 has no bank-0 pin route, and GPIO28..53 remain Linux board lines. The resource is one
`pwm::Token<N>` (managed IRQ: `pwm::Token<N, pwm::Irq<CORE>>`); declared output pins remain in `ProcNPins` for explicit channel attachment.
The entire block, reset and clock are reserved, even for a single output. Another core or
`linux.keep` cannot claim another channel of the same block. See [PWM](pwm.md) for the API,
STATIC register evidence and the hardware results.

## PIO ownership (STATIC)

**STATIC.** `pio = { sms = [0], pins = [12, 13, 22, 23] }` は M3 制御窓と APB FIFO 窓を
一方のコアに予約する。`sms` は 0–3 の重複しない番号で、1 個以上が必要。
`pins` は省略可能で、GPIO0–27 の未使用ピンを選ぶ。生成された `PioParts::SM_MASK` が
SM の選択を示す。PIO に予約したピンは同じコアの `pins` に `PioPin<N>` として渡る。

`clock.authority = "rp1"` と `linux.gpiomem = "disable"` が必要。NOTE の BlockId 66 は
PIO 全体を表し、SM の選択は生成コードに保持する。PIO APB の reset は宣言したコアが扱う。
最終 DTB では、stock PIO と firmware RPC の無効化、GPIO の予約、PIO IRQ と DREQ の
競合を確認する。PIO を必要とする Linux クライアントは board overlay で無効にする。

**STATIC.** For PIO RX FIFO IRQ waits and DMA prefill, declare `pio`, `dma`
with a pool and a `wait_timer` on proc1. The generated PIO IRQ and DMA IRQ40
capabilities support FIFO WFE and transfer completion without a custom
handler. GPIOs assigned to PIO are reserved through the existing OWNERSHIP
NOTE records. Give native PWM and its PIO capture input separate GPIO
claims. [Motion fixture declarations](../lab/pio-parity/motion.toml) ·
[PWM capture declaration](../lab/pio-parity/motion-pwm.toml)

**HW · 2026-11-30 JST.** The motion fixture's live DT reserved the
loopback GPIOs declared by each profile. Linux PIO, firmware RPC and DMA
were disabled. The PWM fixture also kept the Linux PWM0 driver disabled.
