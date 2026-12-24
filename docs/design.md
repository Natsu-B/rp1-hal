# rp1-hal 設計（2026-10-23 版）

根拠の強さ: **HW** = 実機で測定、**STATIC** = 逆アセンブル、**DOC** = 資料・Linux ソース、**HYP** = 仮説。
根拠の出典はリポジトリ外の調査記録（RP1 の知識ギャップ調査 2026-10-22、以下 KG）、旧 HAL の棚卸し（2026-10-23）、旧草案（2026-10-23）。

## 1. 方針

1. rp-hal と同じ使い勝手（PAC / 所有権トークン / 型状態 GPIO / `Clocks` / embedded-hal 1.0）で RP1 の M3 を書ける。
2. proc0 と proc1 は **1 イメージ**。コア間で共有データを直接受け渡しできる。
   その代わり「どのコアで動く関数か」「どのコアから触るグローバルか」をビルド時に検査する（§5）。
3. **Linux 側はカーネル内部 API に依存しない。** DT の変更とユーザープロセスだけで連携する（§6）。
4. **RTOS は載せない。** 割り込み駆動のドライバとコアごとの main ループ。非同期が欲しければ Embassy executor をコアごとに 1 つ（任意）。
5. 所有権・メモリ・通信路の宣言は **ファーム crate の `Cargo.toml` の `[package.metadata.rp1]`** に書く（別ファイルは置かない）。
   ビルドはこれを読み、型・linker script・`.note.rp1` を生成する。ローダーは `.note.rp1` と `.rp1.dtbo` を読む（§4）。
6. BCM2712 側 third stage loader は、Raspberry Pi の通常の起動（SD / TFTP、config.txt、cmdline.txt、overlay、initramfs）に
   1 段挟まるだけの素直な形にする（§7）。

## 2. 構成

```
./
  rp1-pac      regdb → Rust。Interrupt / irq.x を含む
  rp1-rt       1 イメージ・2 コアの起動。メモリ展開、#[entry] #[proc0] #[proc1] #[isram] #[shared]、sync（Spsc）
  rp1-hal      ドライバ、embedded-hal、Clocks、SCMI clock server
  rp1-proto    no_std。.note.rp1、リング、ドアベル規約、wire 形式（M3 / ローダー / Linux 共通、ホストで試験）
  rp1-link     M3 側の Linux 連携（チャネル、リング、RPC、ブロック）
  rp1-dt       DT overlay の適用と衝突検査（純 Rust）
  rp1-build    build.rs 用。metadata → 型・linker script・note・DT overlay の生成（ボード表を同梱）
boot/rp1boot   BCM2712 ローダー本体（SD / TFTP、RP1 の I2C bootstrap、ELF と note の検査）
  rp1-linux    ユーザー空間ライブラリ（UIO）
  rp1-capi     rp1-linux の C の窓口（rp1.h、librp1）
  rp1-macros   属性マクロ（rp1-rt と rp1-proto が公開する）
  rp1-pinmux   ピンと機能の表（rp1-build、rp1-dt、rp1-regdb から使う）
  rp1-regdb、cargo-rp1（ビルド・ELF 検査・バンドル。run は案）
rp1-build/src/board.rs  rpi-cm5 のインスタンス、既定の所有権
examples/      両コア + Linux 連携の最小例
lab/           実験・診断（公開 API ではない）
```

依存の向き: `rp1-pac ← rp1-hal ← rp1-link`、`rp1-proto` は M3・ローダー・Linux の全部から使う。
`rp1-hal` は通信路の端点も Linux のプロセスも知らない。Linux と分け合う資源（PCIe endpoint、Linux 用ブロックの準備、SCMI の clock）は
`rp1-hal` が扱うが、宣言した時だけ動く。Linux と通信しないファームでも使える。

## 3. メモリの使い分け

### 3.1 事実

| 領域 | 大きさ | 見える相手 | atomic RMW | 速さ | 根拠 |
|---|---|---|---|---|---|
| 共有 SRAM `0x2000_0000` | 64 KiB | 両コア、Linux（BAR2）、DMA | **壊れる**（STREX が失敗を返しつつ書く） | 遅い | HW（KG-a §1.5、G2） |
| ISRAM `0x1000_0000` | 各コア 8 KiB | 自コアのみ（同アドレス別実体） | 可 | 共有 SRAM 実行の約 3 倍 | HW（PROF v3） |
| DSRAM `0x1000_2000` | 各コア 8 KiB | 自コアのみ（同アドレス別実体） | 可 | 読みは 20 倍以上 | HW |
| Linux DDR（outbound 窓） | 窓は 0x8000_0000..0xbfff_ffff の 1 GiB（DOC）。実績は 64 KiB × 2 | M3 と Linux | — | PCIe 越し。M3 からの読み出し遅延は未測定 | HW（SHM）/ DOC |

- ROM は proc0 DSRAM `0x1000_2000..0x1000_30d0` を起動時と watchdog 再起動時に上書きする（STATIC）。
- proc1 は ROM から entry に入る時点で MSP = `0x1000_30d0`（自分の DSRAM）（HW + STATIC）。
- 公式 FW は IRQ53 ハンドラと PCIe EP 状態機械を ISRAM に置く（STATIC、KG-a）。
- 共有 SRAM 末尾 `0x2000_ff00..` は rp1-fw ABI 予約（STATIC）。

### 3.2 配置規則

| 置き場所 | 置くもの | 書き方 |
|---|---|---|
| 共有 SRAM | 全コードと rodata のロード元、`#[shared]` static、Linux から見える領域、DMA バッファ、再起動をまたぐ warm data | `#[shared]` を付けた static（型は §5.3 のものだけ） |
| ISRAM（コアごと） | ISR、ホットループ、実行時の PCIe 状態機械 | `#[isram]`（v0.1 は手で付ける、§3.3） |
| DSRAM（コアごと） | スタック、既定の `.data` / `.bss`、`#[proc0]` / `#[proc1]` static、atomic、executor 状態 | 普通の static（§5 の検査を受ける） |
| 共有 SRAM `0xff00..` | 予約 | linker ASSERT |
| Linux DDR | Linux との共有メモリ（`ring` / `channel` / `rpc` / `block`）。block は「遅くて大きい」外付け RAM としても使う | 宣言 `[[package.metadata.rp1.shm]]`、`rp1::link` が生成する型付き端点。[protocol.md](protocol.md) §2・§5（STATIC） |

既定の `.data` / `.bss` を DSRAM に置く理由: 依存 crate が static の atomic で RMW をしても壊れない。
大きなバッファは DSRAM に入らないので明示的に `#[shared]` にする。

### 3.3 ISRAM に置くものの決め方

ライブラリ全体を ISRAM に入れるのではなく、速さが要る部分だけを入れる。

**v0.1**: 手で付けた `#[isram]` の関数と ISR だけを ISRAM に置く。両コアに同じ ISRAM イメージを展開する（共通、各コア 8 KiB）。
予算超過は linker の ASSERT でエラー。

**実測（HW、2026-10-29、cold boot ×2）**: M3 のコアクロックは **約 50 MHz**（SysTick 50154 / timer 1004 µs）。
これは clk_sys が XOSC のままだったため。`clocks::Authority::init` が clk_sys を PLL_SYS 200 MHz（公式ファームと同じ）へ切り替えた後は SysTick 200099 / timer 1000 µs（HW、2026-10-29）。以下のサイクル数は 50 MHz 時のもの。
1 回あたり: DSRAM 読み 6.0 / 書き 5.0 サイクル、共有 SRAM 読み書き 12.6、DDR（outbound 窓）読み 66（1.32 µs）、posted 書き 26.8（0.54 µs、`dsb` を足しても同じ、STM の 4 語バーストでも 23.6/語）。
PCIe を 2〜200 µs 空けても書き・読みの時間は変わらない（ASPM の復帰待ちではない）。
全語を DSRAM に置いたリングでも、コードが共有 SRAM にあると push 820 / pop 843 サイクル/件、ISRAM に置くと 314 / 320 になる（命令取得が律速）。

**ライブラリの既定（v0.1 以降、STATIC + HW）**: 次を `#[isram]` で ISRAM に置く。冷たい経路は `#[rp1_rt::cold]`（`.text.cold`、共有 SRAM）に分ける。
- `rp1-proto`: `RingTx::push` / `push_slice`、`RingRx::pop` / `pop_into`（feature `isram`、既定で有効。ホストでは何もしない）
- `rp1-hal`: 既定では SCMI（IRQ57）と PERSTn 検出器（IRQ53）は proc0 の割り込みで処理し、ハンドラは共有 SRAM に配置する。proc0 のループで poll するものは無い（STATIC）
  - [`platform::Prepared::start`](../rp1-hal/src/platform.rs) の手順 6 で、既定では SCMI サーバーとゼロ初期化した計数を proc0 の DSRAM にまとめて置く。
    既定では手順 9 で `PLAT_SCMI` を `Serving`（要求数 0）にしてから IRQ57 を有効にする。proc1 が担当するときは proc1 が公開し、proc0 の IRQ57 は中継する（STATIC）。
  - 将来 Linux を再起動せずにアプリだけを入れ替える間も、常駐する SCMI サーバーは動かし続け、チャネルを再初期化しない（DOC）。
- 使う側のホットループ（例: lab の proc0 `idle0`、proc1 `wait_command`、バッチ送受信）は手で `#[isram]`。配列の `==` は `memcmp`（共有 SRAM）を呼ぶので避ける

**v0.2（自動配置、実装済み・STATIC。shm-firmware の最終ビルドで HW）**: `cargo rp1 build <cargo build の引数>` が 2 段リンクする。
1 段目のリンク後に `cargo-rp1::isram::plan` が呼び出しグラフ（objdump の直接分岐と long-branch thunk）を作り、根から到達する関数を
`rp1-isram-auto.x`（`*(.text.<symbol>)` の並び）にして、`RP1_ISRAM_PLAN` 経由で rp1-build が `.isram` 内に `INCLUDE` させて 2 段目をリンクする。
最後に計画した関数がすべて ISRAM にあることと予算を検査する。`cargo rp1 isram-plan <elf>` で計画だけ表示できる。
- 根: `.isram` にある関数（手で付けたもの）と、両ベクタ表の例外ハンドラ。
- 止める所（共有 SRAM に残す）: `.text.cold`、名前が panic / fmt / `_fail` / `failed` のもの、リセット経路が ISRAM のコピー前に使う関数（`__rp1_reset*`、`__rp1_initialize` から各コアの main までの到達集合、例: `memcpy`）、別の記号と同じアドレスのもの（LLVM が同一の関数をまとめたもの。例: `loop { wfe }` だけの main と `__rp1_default`。入力セクションの名前はどちらか一方で、ELF からは分からない）。
- 間接呼び出し（関数ポインタ、`dyn`）は見えない。共有 SRAM に残るだけで正しさには影響しない（両コアの ISRAM は同じ内容）。
- link.x は `.isram` を `.text` より前に書く（入力セクションは最初に一致した規則へ行く）。`.text` は別の PT_LOAD（`code`）にして、`.isram` のロード位置と重ねない。
- `.rodata` は実行不可の出力 section に置く（同じ `code` segment）。`cargo rp1` は関数 symbol の範囲だけを命令として読み、実行可能 section に padding 以外の data があれば拒否する。隙間の詰め物（`0xd4d4`）も分岐として数えない。実行不可の section に関数 symbol があれば拒否する。symbol のない data に埋めた命令は検出できない（限界）。
- STATIC: rp1-proto の feature `isram` を切ったビルドで、ring の 4 関数（1070 B）が自動で ISRAM に入り、合計は手で付けた場合とほぼ同じ（2344 B / 2336 B）。

**未実装（v0.2 の残り）**: コアごとの ISRAM overlay（片方のコアだけから到達する関数）、64 bit 除算・fmt への到達の警告、`memcpy` 等をリセット経路と別に ISRAM に複製すること、ベクタ表（VTOR）の ISRAM 化。

**以前の v0.2 案（参考）**:

- 根（root）: `#[isram]` を付けた関数と、各コアのベクタ表に載る ISR。
- `cargo-rp1` が最終 ELF の呼び出しグラフから根の到達集合を求め、それを ISRAM に配置する（2 段リンク）。
  - 片方のコアだけから到達する関数 → そのコアの ISRAM overlay。
  - 両コアから到達する関数 → ISRAM の「共通部分」。同じアドレスで両コアの ISRAM にコピーする（両コアの予算を同じだけ使う）。
  - それ以外（初期化コード、まれにしか呼ばない関数）は共有 SRAM のまま。両コアから呼べ、ISRAM を消費しない。
- 予算超過、または根から 64 bit 除算・`core::fmt`・panic の書式付き経路に到達したら、警告かエラーにする。

見積もり（現 PoC の `RP1.elf` 56d2e249 を静的解析）: コード全体 40.8 KB（FreeRTOS と OpenAMP を含む）。
proc1 の entry とホットループからの到達集合は 6.9 KB / 38 関数（本体 2.7 KB、64 bit 除算 0.9 KB、プロファイラと初期化を含む）。
ホット部分だけなら 3〜4 KB 程度で 8 KiB に収まる見込み。公式 FW が ISRAM に置いている量は 2.6 KB（STATIC）。
共有 SRAM のアクセスは 1 回 1 µs 未満、コア間の競合でも約 2 倍（HW、§3.4）なので、ISRAM に置かなくても動作はする。

### 3.4 PCIe 初期化中の共有 SRAM

実機確認（HW、2026-10-23、cold boot ×1）:
proc0 が RP1 側の PCIe エンドポイントを立ち上げ、ホストが RC を再初期化して BAR2 を読む区間に、proc1 が ISRAM から共有 SRAM を
3 秒間計測した。**データ不一致 0、フォルト 0、1 アクセス最大 42 サイクル（約 50 MHz 時）**で、PCIe の再初期化の時点に段差は無かった（HW）。
最初の約 1.1 秒だけ 1 回の計測あたり 40→最大 92 サイクルに増えたのは、proc0 が共有 SRAM 上のコードを実行していたためのコア間競合と見られる（推論）。
「不定」に見えたのはホスト側だけで、リンクが落ちている間は BAR2 の読み出しが 0xffffffff になる（HW）。
未確認: Linux 起動時の PCIe probe、実行中の PERST / hot reset、ホスト DMA、200 MHz 時。

このため規則は「共有 SRAM が壊れる」前提ではなく、次の 2 点を前提にする。
(a) リンクが落ちている間、ホストから見た BAR2 は無効、(b) 実行時の PCIe 状態機械（v1.0）は未確認なので ISRAM に置く。

規則:

1. cold boot のエンドポイント立ち上げ中も、M3 は共有 SRAM を通常どおり使ってよい（HW、1 boot）。コアを止める・PCIe 用の特別な区間を設ける必要はない。
2. Linux から見える領域（BAR2）は世代番号を持ち、リンク確立後に新しい世代を書いてから有効化する。Linux 側は 0xffffffff や世代の変化を見たら読み直す。
3. 実行時の PCIe イベント（Linux の PCIe probe、PERST、hot reset、L2）は未確認。v1.0 の PCIe 状態機械は ISRAM に置き、同じ計測（proc1 サンプラー）で確認してから規則を緩める。
4. コア間の競合で共有 SRAM アクセスは約 2 倍まで遅くなる（HW）。遅延が問題になる処理は ISRAM / DSRAM に置く（§3.2、§3.3）。

## 4. 所有権の宣言と `.note.rp1`

### 4.1 宣言（ビルド前に必要）

ファーム crate の `Cargo.toml` に書く。記述例は [宣言の全項目](declaration-and-note.md#12-全項目)を参照。

`rp1-build`（build.rs）がこれを読んで次を生成する:

- コアごとの `Proc0Resources` / `Proc1Resources` 型（宣言していない周辺は存在しない → 使うとコンパイルエラー）
- `rp1-layout.x`（共有 SRAM の区画、ISRAM / DSRAM overlay、予約）
- `.note.rp1` の中身

`cargo rp1 check <elf> --dtb <firmware の DTB>` で、宣言と Linux DT の衝突（Linux が使っているピン・周辺・IRQ）をデプロイ前に検出する。

### 4.2 `.note.rp1`

詳細な形式は [declaration-and-note.md](declaration-and-note.md) §2。

旧 `Rp1BootInfoV1`（固定長、所有物は 64 bit のビット列）を TLV に広げる。ローダーと Linux 側ツールはこの形式で宣言を読む。
中身: ABI 版、entry / スタック、メモリ配置、コアごとの所有物（ピン・ブロック・IRQ）、clock 権限、通信路（領域・ドアベル・UIO 範囲）、
ファーム版、宣言のハッシュ。形式の正本は `rp1-proto`。

### 4.3 ファームだけを入れ替える時の境界（DOC、未実装）

Linux を動かしたままファームを入れ替える機能は無い。作る時に守る規則を先に決めておく。`cargo rp1 check` もローダーもこれを検査しない。

- **起動時に固定されるもの**: Linux は起動時の DT でだけ構成を決める。`rp1:doorbell` / `rp1:irq` などの UIO ノード、
  所有権のために無効にした Linux デバイス、ピンの予約、共有メモリの予約の大きさ、PLATFORM の役割は、次に起動するまで変わらない。
- 後から入れるファームの所有権は、起動時の宣言の部分集合でなければならない。CLOCK、共有メモリの合計の大きさ、ドアベルの経路、PLATFORM は
  起動時の宣言が確保したものの範囲に収まらなければならない。
- **writer の停止と排出**: 共有メモリを再利用する前に、前のセッションの writer（Linux のプロセス、両コア、DMA）がすべて止まり、
  出した posted 書き込みと DMA が届き終わっていなければならない。コードはこれを確かめない（[protocol.md](protocol.md) §4.2 の前提）。

## 5. コアの区別とグローバル変数（誤用を「書けなくする」）

方針（2026-10-23 変更）: リンク後に誤用を見つけてエラーにするのではなく、型と配置で誤用を書けない形にする。
リンク後の ELF 検査は、確実に分かる事実（共有 SRAM 上の LDREX/STREX、ISRAM・DSRAM の予算）だけに使う。

### 5.1 規則

| 対象 | 置き場所 | 共有されるか | 守る仕組み |
|---|---|---|---|
| 普通の `static`（自分のものも外部 crate のものも） | コアごとの DSRAM に別コピー | されない（thread_local と同じ意味） | 配置そのもの。両コアから触っても競合は起きない |
| `#[shared] static` | 共有 SRAM | される | 型が `SharedSafe`（例: `rp1_rt::sync::Spsc`）でなければ rustc エラー |
| `#[proc0] static` / `#[proc1] static` | DSRAM | されない | それぞれ `Local<T, Proc0>` / `Local<T, Proc1>` に包まれ、対応するコアのトークンが無いと読めない（rustc） |
| コア専用の処理 | — | — | 資源（`rp1::Proc0Resources` の中身）やトークンを引数に取る。相手コアは持っていないので呼べない（rustc） |
| コア間で渡すもの | — | — | `Spsc` は `Message` を値渡しする。DSRAM へのポインタは渡せない（rustc） |
| 割り込み | 各コアのベクタ表 | — | `#[interrupt(proc1)]` でコアを明示し、線（`Line<N>` を持つ `Binding`）は宣言でそのコアが所有したときだけ生成資源に入る。所有しない線のハンドラは `cargo rp1 check` がエラーにする。公開する線は実機で NVIC まで届くと確かめたものだけ（`docs/interrupts.md`） |

### 5.2 リンク後の ELF 検査（cargo-rp1、v0.1）

- 共有 SRAM を対象にする LDREX/STREX があればエラー。
- ISRAM・DSRAM・共有 SRAM の予算超過はエラー（linker の ASSERT と同じ内容を分かりやすく表示）。
- 呼び出しグラフの到達解析は v0.1 では行わない。v0.2 の `cargo rp1 build` / `isram-plan` が ISRAM の自動配置に使う（§3.3）。現在は常駐部と hot exit の検査にも使う。

### 5.3 この方針の副作用（受け入れる）

- DSRAM は各コア 8 KiB からスタックを引いた残り。外部 crate の大きな static は DSRAM に入らずリンクエラーになる。その場合は
  大きなバッファを `#[shared]` にする。外部 crate のセクションを共有 SRAM に移す指定（宣言で `shared_sections = [...]`）は案（未実装）。
- 外部 crate の「一度だけ取れる」仕組みはコアごとに別のフラグになり、両コアで取れる。rp1-hal の資源は宣言から型で分けるので影響しない。
  抜け道の `pac::Peripherals::take()` は `unsafe fn` にする（両コアで取れること・宣言を迂回することを利用者が引き受ける）。`steal()` も `unsafe`。
  `cortex_m::Peripherals::take()`（NVIC、SysTick など）はコアごとに別の実体なので、コアごとに取れるのが正しい。
- 両コアに同じ static があることを「1 つのグローバル」と思って使うと、値が共有されない。`#[shared]` を使うよう文書と例で示す。

### 5.4 共有に使える型

STATIC: `rp1_rt::sync::Spsc<T, N, Writer, Reader>`（1 書き手 1 読み手、コアを型引数で固定）。
案（未実装）: `Shared<T: Copy>`（volatile load/store のみ）、`SeqLock<T>`、`ExacMutex<T>`（EXAC によるコア間排他、HW H8）。
RMW atomic のメソッドは持たない。

## 6. Linux 連携（DT とユーザープロセスだけ）

| 機能 | 方法 | 依存するもの |
|---|---|---|
| RP1 が使う周辺を Linux から外す | ローダーが note に従い DT ノードを `disabled`（`__symbols__` のラベルで探す） | DT のラベル |
| ドアベル・リング・bulk | DT の `generic-uio` ノード（共有 SRAM、doorbell、reserved-memory、IRQ）→ `/dev/uioN` で mmap と IRQ 待ち | UIO の公開 ABI |
| clock（RP1 が権限を持つ場合） | clk-rp1 を SCMI（`arm,scmi` + rp1 mailbox + shmem）に差し替え | SCMI の DT binding |
| RPMsg | 使わない（`lab/` に残す） | — |

### 6.1 rp1-proto と OpenAMP/RPMsg の比較

どちらも「共有メモリ上のリング + 通知」で、物理的な経路は同じ。違いは Linux 側の層。

| | OpenAMP/RPMsg（旧 PoC） | rp1-proto |
|---|---|---|
| 実測 | RTT p50 5.7 ms / p99 8.1 ms、179 往復/s（496 B エコー、M3 は FreeRTOS タスク、HW 2026-10 の OpenAMP 評価） | ドアベル RTT p50 4.1 us / max 8.0 us（proc1 ISRAM ISR、Linux はビジーポーリング、HW 2026-10-23） |
| Linux の経路 | mailbox IRQ → remoteproc / virtio / rpmsg bus → rpmsg_char → read/write（コピー） | UIO で mmap（ゼロコピー）。待ち方は IRQ（`read(/dev/uio)`）かポーリングを選べる |
| 1 メッセージ | 最大 496 B | 制限なし（リングの設計次第） |
| カーネル依存 | `stm32-rproc` の attach 挙動、`COMPILE_TEST` + `STM32_RPROC` が必要 | UIO の公開 ABI のみ |

上の 2 つの実測は条件が違う（RTOS の tick、通知方式）ので直接は比べられない。仕組みの上では rp1-proto が遅くなる理由は無い。
注意点:

- **UIO の IRQ 待ち**: 当初は数十 µs 級と見込んでいた（HYP）。直接の IRQ RPC の往復は p50 12.80–12.98 µs、p99 13.24–13.28 µs（HW、2026-12-08、[Link RPC round-trip evidence](evidence/link-rtt.md)）で、Linux の起床を含む。既定は IRQ で、ポーリングは明示の選択肢。
- **キャッシュ**: UIO の物理メモリ mmap は非キャッシュになるので、Linux DDR の bulk を CPU で大量に読むと遅い。
  必要なら cacheable に mmap し、ユーザー空間から DC CIVAC で保守する（arm64 Linux は EL0 からの DC 命令を許可、DOC）。測定して決める。
- 多重化、流量制御、名前解決、標準ツール（rpmsg_char、tty）は自前で用意する必要がある。

### 6.2 検証の状況（HW、2026-10-28）

- **済（HW）**: `uio_pdrv_genirq` に `of_id=generic-uio` で bind できる。BAR2 末尾 16 KiB（0x1f0040c000）と GPIO INTF ページ
  （0x1f000d0000、pinctrl と同じページ）を RW で mmap でき、読んだ値は /dev/mem と一致。書き込みは未試験。
- **否定（HW）**: HOST_EVENTS → hwirq58（Linux の IRQ159）は `rp1-mailbox` が専有していて、同じ hwirq の UIO ノードは
  `Flags mismatch` / -EBUSY で probe に失敗する。両ドライバとも IRQ 共有を許さない（STATIC）ので、イベント bit を分けても共有できない。
- **mailbox を外して UIO が hwirq58 を取る案（HW 2026-10-28）**:
  overlay で `rp1-mailbox`・`/firmware/scmi`・OpenAMP `remoteproc` を `status = "disabled"` にし、generic-uio ノード
  （SYSCFG ページ + BAR2 末尾 16 KiB、`interrupts = <58 4>`）を足すと、Linux は起動し UIO が IRQ159（hwirq58）を取れる。
  - 往復（Linux が SCMI shmem に要求を書き PROC_EVENTS を立てる → M3 proc0 の SCMI サーバーが応答し HOST_EVENTS を立てる）:
    ビジーポーリング p50 66.2 / p99 66.9 µs、UIO の `poll`+`read` p50 71.1 / p99 88.8 / max 101.5 µs（各 2000 回）。
    どちらも往復値（要求の書き込み・転送・M3 の処理・応答の検出を含む）。UIO の上乗せはポーリング比 p50 で約 +5 µs、p99 で
    約 +22 µs（分布の差、HW）。往復のうち約 60 µs が M3 の SCMI 処理という内訳は HYP（M3 内の開始・終了を測っていない）。
  - **注意（HW）**: 1 回の通知につき UIO の起床が 2 回起きる。HOST_EVENTS を消して `write(1)` で再度有効にした直後に、
    もう 1 回届く（原因は HYP: マスク中に保持された割り込みがアンマスクで再送される）。受け手は起床を「合図」として扱い、
    リングの状態で判断する（空振りを許す）。
  - **衝突（HW+STATIC）**: SCMI（`mboxes = <&rp1_mbox 0>`）が使えなくなり、SCMI クロックを使う serial@34000 は deferred のまま。
    `clock.authority = "rp1"`（既定）とは両立しない。
- **v0.1 の決定（2026-10-28、feat/v0.1-core の §9）**: rp1-mailbox と SCMI は残し、proc1 → Linux はポーリングで待つ。
  IRQ が必要になったら、(a) RP1 内の未使用周辺の割り込み線を M3 から立てて UIO で受ける（HYP）、(b) `clock.authority = "linux"`
  の構成でだけ上の mailbox を外す案を使う（HW で成立）、のどちらかを検討する。
- **配置（STATIC）**: 今の SCMI shmem（`scmi@d7c0`、0x100 byte）は BAR2 末尾 16 KiB の中にある。link ページ全体を使う前に
  SCMI shmem を移すか、link の配置でその範囲を予約する。
- **済（HW）**: UIO mmap（BAR2 SRAM）への書き込みは M3 から見える（SCMI 要求 2000/2000 が解釈され応答）。
- **hwirq58 以外の IRQ 経路（HW 2026-11-04、`<lab-log>`）**: RP1 の 61 本の割り込みはそれぞれ PCIe MSI-X の vector で、
  `MSIX_CFG(n)`（PCIE_APBS 0x40108008 + 4n）の TEST bit は割り込み源と OR される（DOC）。Linux のドライバが無く、
  源を RP1 が握れる vector 29（TIMER アラーム 3、2026-11-05 に vector 57 から変更）を使い、proc1 が TEST を SET/CLR エイリアス（0x800/0xc00、Linux の rp1 ドライバと同じ）でパルスし、
  Linux は rp1 ノードの子の generic-uio（`rp1:irq`、`interrupts = <29 1>` 立ち上がりエッジ）で受ける。hwirq58・rp1-mailbox・SCMI
  には触れない（serial@34000 は probe、UART1 送受信も合格）。
  - `host_irq = true` は 1 コアだけが宣言できる。生成された `VectorOwner` はそのコアのスレッドだけが持ち、
    リンクの ticket を公開した後にパルスする（STATIC、protocol.md §3.3）。
  - **割り込み源（TIMER アラーム 3）**: vector 29 の源は `TIMER.INTS` bit 3 =（INTR & INTE）| INTF（DOC、RP2040 と同じ形）。
    `host_irq` が宣言上 `TIMER.ALARM3` を所有し（他のコアの `timer = ["ALARM3"]` は E3）、rp1-hal はその INTE/INTF を立てない
    ので源は 0 のまま（INTR は立っても INTE=0 なら出ない。HW: 実行中 INTR=0x3、INTE=0）。前に動いたファームが残した状態に
    備え、`VectorOwner` の生成時に INTE bit 3 を落とし（clear alias）、INTF bit 3 を落とし（clear alias）、INTR bit 3 を W1C する
    （STATIC: rp1-regdb `timer.toml` の INTE/INTF/INTR と atomic clear +0x3000、`device.toml` TIMER_3 = 29。INTF bit 3 は
    HW 2026-11-05 の devmem で 0x8 → 立つ・0 → 解除の plain RW。PAC の INTF writer は非公開。ARMED の W1C は unverified なので
    アラーム自体は disarm しない。INTE=0 なら発火しても INTR だけ）。Linux の DT に RP1 hwirq 26..29 の
    利用者は無い（STATIC、調査範囲は protocol.md §3.1）。HW（2026-11-05、cold boot 2 回）: Linux から `TIMER.INTF` bit 3 を
    立てると `rp1:irq` が 1 回起床（bit 2 では 0 回）し源の特定を確認、立てたままの間は TEST パルスがエッジにならない
    （10 回とも起床なし）。解除後は元通り。
  - 旧 vector 57（PROC_MISC）を捨てた理由: 57 は Linux の rp1 ドライバの番号表で `RP1_INT_PROC_MISC`（DOC、dt-bindings rp1.h）
    だが源が特定できず（mailbox PROC_EVENTS ch0/ch3 は HW 2026-11-04 で否定）、源だけを止める方法も無かった（MSIX_CFG の
    ENABLE は TEST も止める）。往復の数値は vector 57 と 29 で差が無い（下）。
  - 受け手の約束: 起床は合図。起床のたびと元の期限でデータと ticket を見直す。arm した後の期限の走査で count なしに見つけた
    データは、readiness 待ち（`wait`・`wait_any`）では `NotifyLost`、受信（`recv`）と RPC ではそのまま返す（protocol.md §3.4）。Linux が vector を有効にする前（UIO の最初の `write(1)` の前）の
    パルスは失われる。UIO が無効の間（起床から `write(1)` まで）の複数のパルスは 1 回にまとまる（lazy disable）。
  - 往復（Linux が GPIO27 INTF ドアベル → proc1 が link+0x14 に返してパルス → `poll`+`read` で起床）: cold boot 2 回で
    2000 回 p50 8.5 / p99 10.3〜10.7 / max 14.5〜17.5 µs、5000 回 p50 7.8〜8.6 / p99 10.4〜10.9 / max 14.8〜16.8 µs。
    同じ起動のポーリングは p50 2.4 µs。空振り起床・重複は 0（UIO の計数は通知数と一致。SCMI の要求が無い間の測定）。
    vector 29（HW 2026-11-05、cold boot 2 回）: 2000 回 p50 8.6〜8.8 / p99 10.6〜12.1 / max 14.1〜14.5 µs、5000 回 p50 8.7〜9.7 /
    p99 10.6〜11.7 / max 19.9〜26.1 µs、SCMI 要求 600 回と並行の 2000 回 p50 8.3〜9.1 / p99 10.2〜10.9 µs。空振り・取りこぼし・
    重複 0。SCMI 要求 60 回で `rp1:irq` の起床 0。非 root（UIO を group 所有 0660 にした uid 1000）でも同じ（2000 回 p50 8.7 µs）。
  - 起動直後の `stale=1`（HW 2026-11-05）: ポーリング中も proc1 はパルスするので、返答 2 回以上のポーリングの後に UIO を
    開くと、マスク中に保留された 1 エッジが最初の `write(1)` で再送される（返答 1 回なら 0、IRQ → IRQ なら 0 を実機で確認）。
    不具合ではなく、受け手の見直しで吸収される。
  - 注意: ノードをルートに置くと fw_devlink が rp1 ノードを供給元として待ち続け deferred になる（HW）。rp1 の子に置く。
    UIO の reg は PCIE_APBS の 16 KiB（16K ページのカーネルの最小単位）だが、マップは使わない。
- **リングの割り込み通知（`notify = "irq"`、往復は HW、競合の議論は STATIC）**: リングは既定で `notify = "irq"`。RP1 → Linux のリングは
  vector owner のコアが担当する。送信側は公開を同じ窓の readback で完了してから RX ticket を確認し、arm された ticket
  にだけ 1 回通知する。Linux の端点は排他の `rp1:irq` listener で眠り、元の期限で再確認する。手順と競合の議論は
  protocol.md §3。スループットと CPU 使用率はこの手順で測り直していない。
  - ホストのテスト: `rp1-proto` の ticket の模型が、posted 書き込みの遅れを含む publish と arm の全インターリーブを列挙する。
- 未測定: M3 から見た Linux DDR の遅延・帯域。

## 7. BCM2712 third stage loader（`boot/rp1boot`）

```
VPU firmware（config.txt / cmdline.txt / overlay / initramfs を通常どおり処理。rp1 用の設定は書かない）
  → kernel=rp1boot.img
      1. 自分が起動した経路（/chosen/bootloader の boot-mode）で SD(FAT) か TFTP を選ぶ
      2. 同じ経路・同じ配置から rp1.elf と本来のカーネルを読む
      3. .note.rp1 を検査し、ELF の .rp1.dtbo を DTB に最後に当てる（rp1-dt）。当てた後の DTB で、他のノードが RP1 のピンを
         pinctrl で取っていないかを検査する（衝突時は無効化または停止）
      4. I2C で RP1 を bootrom に戻して書き込み、起動する。共有メモリの物理アドレスをハンドオフ語に書く
      5. overlay を当てた DTB で、本来のカーネルへ EL2 でジャンプ（initramfs は束から、cmdline は firmware が用意したもの）
```

- 上の手順 1〜2 は旧案。今の正は [loader.md](loader.md)（大きなファイルは VPU ファームが束として読み、ローダーは SD・TFTP を持たない。v0.1 実装は §6）。
- Linux 用の DT の調整はビルド時に overlay として生成して ELF に入れ、ローダーが最後に当てる（declaration-and-note.md §3）。
- SD と TFTP は「ファイルを読む部分」だけが違う。ファイル名と配置は同じ。
- 旧 PoC の実験用 feature（約 50 個）と hash 固定値は持ち込まない（`lab/`）。
- HW（2026-10-29）: firmware が置いた束の中の initramfs をコピーせずに引き継げる。`/chosen/bootargs` はそのまま使うが、firmware は既存の bootargs を前に足して約 1966 B で切る（loader.md §6）。

## 7.1 Linux 共有メモリの確保（`shm`）

物理アドレスはビルド時にボード表の固定領域から決め、overlay の `reserved-memory`（no-map、連続）と
shm ごとの `generic-uio` ノードに焼き込む。ローダーはそのアドレスを共有 SRAM のハンドオフ語に書く。
proc0 は生成された `rp1::link::enable_on_request`（または `enable`）で宣言した領域をゼロ化する（STATIC、[protocol.md §4](protocol.md#4-セッション)）。

STATIC（v0.1 実装）: rpi-cm5 は `0x2200_0000`、予約全体は 1..16 MiB。既存の scratch/openamp 予約を拡張しない。
Linux の PCIe probe/PERSTn 完了後、UIO の link ページで初期化を要求し、proc0 が `rp1::link::enable_on_request` で ATU と領域を初期化する。
公開は PERSTn 検出器（IRQ53）が `Up` の間だけで、ATU の設定と `SHM_STATUS = 1` はそれぞれ割り込みを止めた区間で検査してから行う（STATIC、ホスト試験のみ）。
具体的な API・ローダーの開発用パッチ・検証方法は [lab/README.md](../lab/README.md)。
HW（2026-10-29、同じ組で cold boot 2 回）: 2 MiB 予約の全語を M3 窓から書いて読み戻し一致、ring は各向き 10^6 件で欠落・破損 0、
block 1 MiB は両向き全語一致。M3 から DDR: 読み遅延 約 1.32 µs/語、走査読み 約 3.0 MB/s、書き 約 5.9 MB/s。
ring は RP1→Linux 0.76 MB/s、Linux→RP1 0.35 MB/s（16 byte）で、Linux を止めても M3 側の push 約 20 µs / pop 約 43 µs が律速。
Linux 側 uncached の block 読み 約 335 MB/s、書き 約 247 MB/s。M3 側が遅い原因は未特定（HYP: 共有 SRAM からの命令取得と proc0 のポーリングとの競合）。
各コアは Ready を確認した `p.link.try_open()` から、自分が所有する型付き端点を受け取る（STATIC）。
端点の配置と DDR ヘッダーに書く note のハッシュはビルド時に決まる。PCIe リセットで ATU は消える（HW、2026-09-29）ため、
公開した窓の寿命は当該 cold boot に限られる。
公開後のリセットは IRQ53 が検出して `SHM_STATUS = SHM_WINDOW_LOST` にする（STATIC。検出の経路は実機で起こしていない）。

測ること（最初の縦 1 本で）: M3 からの DDR 読み出し遅延・帯域・書き込み帯域、Linux 側 uncached（UIO）と cached（/dev/mem + DC CIVAC）の読み書き速度、UIO の IRQ 待ち遅延。

### 7.1.1 Linux 側の確保と mmap（DT とユーザープロセスだけ）

- ビルド時に生成し、ローダーが当てる overlay（declaration-and-note.md §3）が `reserved-memory`（`no-map`、連続、1 MiB 単位）を 1 つ足す。物理アドレスはボード表の固定領域。
  既存の `rp1-ddr-scratch@21000000`（64 KiB、`no-map`）と同じやり方を一般化したもの（HW 実績あり）。
- overlay が全領域をまとめた `generic-uio` ノードを 1 つ足す（名前 `rp1:shm`、mapping だけ。範囲は protocol.md §1.1）。RP1 → Linux の割り込みは
  別のノード `rp1:irq`（`host_irq = true` のときだけ、MSI-X vector 29）で受ける。`/sys/class/uio/uioN/name` で探す。
  標準カーネル（6.12.75-rpt-rpi-2712）は `CONFIG_UIO=m`、`CONFIG_UIO_PDRV_GENIRQ=m`（設定ファイルで確認。実機での動作は下の HW の行）。
  アクセス権は udev ルールでグループ（例 `rp1`）に与え、root を不要にする。rp1-build が `70-rp1.rules`（次の 2 行）を書き出す:

  ```
  SUBSYSTEM=="uio", ATTR{name}=="rp1:*", GROUP="<uio_group>", MODE="0660"
  SUBSYSTEM=="uio", ATTR{name}=="rp1:header", MODE="0440"
  ```

  Linux が読むだけのノードは 0440（`rp1_proto::uio::READ_ONLY`）。`rp1:timer` のノードはまだ無く、名前だけ予約してある
  （`[[shm]]` の名前に `timer` は使えない）。予約前の DT には `timer` という領域があり得るので、ノードを作るまでは 0440 にしない。`rp1-linux` は `rp1:header` を読み取り専用で開く。
  - STATIC（ホスト試験、同じモードの通常ファイルで代用）: 書き込みで開くと root 以外は EACCES。読み取り専用の mmap は
    `mprotect` でも書けるようにならない（root でも EACCES）。書き込みで開く古いクライアントは新しいルールでは `rp1:header` を開けない。
  - 守らないもの: root は 0440 のノードも書き込みで開ける（`/dev/mem` なども同じ）。グループの利用者は `rp1:link`・`rp1:doorbell`・
    `rp1:shm`（全領域）に書ける。領域ごとに権限を分けることはできない。ルールは後から足したファイルで上書きでき、既にあるノードには再 trigger するまで効かない。
    再 trigger で変わるのはノードのモードだけで、動いているクライアントが既に書き込みで開いた FD と共有マッピングはそのまま
    書ける（権限は open と mmap の時にだけ検査される。DOC: Linux の通常の動作、HW 未確認）。稼働中に差し替えるときは、
    古いクライアントを止めてからルールを適用（`--reload` と trigger）し、その後で新しいクライアントを起動する。
  - HW（2026-12-01、カーネル 6.12.75+rpt-rpi-2712、systemd-udevd 257 の NFS ルート、起動 1 回、計数対象外。dual-core 例と、
    この 2 行をグループ `rp1` で生成したルール。領域ごとにノードがあった layout 3 より前の像）:
    - 起動後のモード: `rp1:header` は 0440 root:rp1、ほかの `rp1:*` 7 ノード（`link`・`doorbell`・`ping-dn`・`ping-up`・
      `channel-dn`・`channel-up`・`irq`）は 0660 root:rp1。
    - グループ内の root 以外の利用者: `rp1:header` は読み取り専用で開けて mmap でき、書き込みで開くと EACCES（`O_WRONLY`・`O_RDWR` とも）。
      読み取り専用の mmap を `mprotect` で書けるようにすると EACCES（root でも同じ）。ほかの 7 ノードは読み書きで開けた。
    - グループ外の利用者: 8 ノードとも読み取り・書き込みのどちらも EACCES。クライアントは EACCES で終了コード 1。
    - 新しいクライアント（`linux-ping` の RPC 1000 回 失敗 0、`--channel`、`linux-status` で Ready / Health Ok）は
      グループ内の root 以外の利用者で動いた。
    - 読み取り専用化の前にビルドしたクライアントは、新しいルールではグループ内の root 以外の利用者で EACCES（終了コード 1）。
      root では動き、古いルール（全ノード 0660）ではグループ内の利用者でも動いた。互換性を壊す変更なので再ビルドが要る。
      新しいクライアントは古いルールでも動いた。
    - ルールの差し替え: `udevadm control --reload` だけでは既にあるノードのモードは変わらず、続けて
      `udevadm trigger --action=add --subsystem-match=uio` を実行すると変わった（古いルールへ・新しいルールへの両方向）。

  HW（2026-11-05、cold boot 1 回、全ノード 0660 だった版）: そのルールと同じ所有（root:1000、0660）にした `rp1:*` UIO を uid/gid 1000（補助グループ無し）が開き、mmap・IRQ の
  read/write(1) まで使えた（旧エコーの IRQ 往復 2000 回 成功、この時点の起動一式のみ）。gid 1001 は EACCES。この時点では udev を通さず
  所有とモードを手で合わせた（initramfs に udev が無かった）。実機の udev での確認は上の 2026-12-01。
- **mmap の属性**:
  - `uncached`（今のビルドが受け付ける唯一の `linux_map`）: UIO の物理メモリ mmap は arm64 では Device 属性になる（DOC: `uio_mmap_physical` が `pgprot_noncached`）。
    Device 属性ではアラインされていないアクセスと `DC ZVA` がフォルトするため、libc の `memcpy` / `memset` を直接使うと SIGBUS になりうる。
    `rp1-linux` は整列した volatile u32/u64 アクセスだけを使い、利用者に生の `&[u8]` を渡さない（STATIC）。
    実測（HW 2026-10-28、UIO で `rp1-ddr-scratch` 0x21000000 の 64 KiB）:
    64 bit 読み出し 893 MB/s、64 bit 書き込み 531 MB/s、32 bit 読み 1 回 約 129 ns。libc `memcpy` は整列済みなら成功
    （読み出し 1.9 GB/s）、非整列は読み書きとも SIGBUS、`memset` は SIGBUS。
  - `cached`: 今のビルドは拒否する（`linux_map = "cached"` はエラー）。以下は過去の実験と、将来 cacheable な経路を作る場合の仮説（HYP）。
    `no-map` を外した領域を `/dev/mem`（`O_SYNC` なし）で cacheable に mmap し、読む前・渡す前に `DC CIVAC` を
    ユーザー空間から発行する（標準カーネルは `CONFIG_STRICT_DEVMEM` 無効なので RAM の mmap が可能。root が必要）。
    HW（2026-11-05）: 今の overlay の `rp1-shm`（`no-map`）を `/dev/mem`（`O_SYNC` なし）で mmap すると Device 属性になる
    （非整列 `ldr` が SIGBUS、64 bit 読み 705 MB/s ≒ UIO）。arm64 の `phys_mem_access_prot` は線形マップに無い pfn を
    noncached にするため（DOC）。比較の通常 RAM は cacheable（7.1 GB/s、非整列可）。EL0 の `DC CIVAC` はどちらでも実行できる。
    よって cached を使うには `no-map` を外した予約が要り、RP1 の書き込みと `DC CIVAC` の正しさは未試験。
    RP1 からの PCIe 書き込みが CPU キャッシュとコヒーレントでない前提での保守。速さと正しさを測ってから採用を決める。
- 順序: RP1 は payload → head を posted 書き込みし、同じ窓への読み出し 1 回で到達を確定してから通知する（protocol.md §2.4）。
- 世代: 領域の先頭に magic と世代番号を置き、proc0 の起動処理が公開する（STATIC、protocol.md §4.2）。Linux 側は世代が一致するまで読まない。

### 7.1.2 制約

- v0.1 は cold boot のみ。PCIe リセットで outbound ATU が消える（HW、2026-09-29）。
- kexec など、ローダーを通らない再起動は非対応（RP1 が古い物理アドレスへ書き続ける恐れがある）。
  通常の再起動では EEPROM のブートローダーが RP1 をリセットするので、書き込みは止まる。
- Linux 側 uncached の速度は上記（HW、2026-10-28 の構成）。M3 から DDR の読み書きの遅延・帯域は §7.1 の HW（2026-10-29 の組）。
  Linux 側 cached の速度は未測定。

## 8.1 v0.1 の範囲

| 入れる | 後回し（v0.2 以降） |
|---|---|
| 2 コアのランタイム（1 イメージ、`#[entry(proc0/1)]`、proc1 起動、DSRAM の既定配置、`#[shared]`/`#[proc0]`/`#[proc1]`） | ISRAM の自動配置（2 段リンク）と到達解析 → 共通イメージ分は実装済み（§3.3、`cargo rp1 build`） |
| 手で付ける `#[isram]`（共通 ISRAM イメージ） | コアごとの ISRAM overlay |
| 宣言 → 型・linker script・note・overlay の生成（rp1-build）、名前付き `channel` / `rpc` | — |
| 起動一式（config.txt、cmdline.txt、rp1-bundle.img、rp1.elf、任意で指定した rp1boot.img）の生成と照合 | async / Embassy |
| ローダー（SD / TFTP、overlay 適用、束と cmdline のトークンの照合、RP1 起動） | Linux 側の cached マップ |
| Linux 共有メモリ `ring` と `block`（UIO、uncached） | 実行時の PCIe 状態機械、Linux 再起動への追従 |
| SCMI クロックサーバー（clock.authority = rp1 が既定のため必須） | PIO / I2S のドライバ（I2C・ADC・SPI・PWM・DMA は v0.1 後に追加: `docs/i2c.md`、`docs/adc.md`、`docs/spi.md`、`docs/pwm.md`、`docs/dma.md`） |
| `log!`（UART0） | `log!` の Linux 通信路への出力 |
| GPIO / UART / timer（alarm、ポーリング）ドライバと embedded-hal | 割り込みハンドラの登録（`#[interrupt(procN)]`、ベクタ生成）と IRQ 駆動の alarm → v0.1 後に実装済み（`docs/interrupts.md`） |
| ELF 検査（共有 SRAM 上の LDREX/STREX、予算） | |

## 8. 進め方（最初の縦 1 本）

1. 静的: `rp1-proto`（NOTE）、`rp1-build`、`rp1-pac`、`rp1-rt`、`rp1-hal`（GPIO / UART / timer）、ELF 検査（§5.2）、`rp1boot`（SD / TFTP）。
2. 実機: proc0 と proc1 が UART に出力し、`#[shared]` の `Spsc` で値を受け渡す。Linux は overlay を当てた DTB で起動し、UIO 経由でドアベルを往復させる。
   §6.2・§7 の未検証項目と、§3.4 の Linux 起動時の PCIe probe をここで確かめる。

## 9. 決定の記録

| 日付 | 決定 | 理由 |
|---|---|---|
| 2026-11-28 | [割り込み優先度](interrupts.md#優先度)を定義する。IRQ57（SCMI）は 1 → 6、生成ドアベルは 5 固定、制御は 2–4、デバイスは 4、IRQ53（PERSTn）は 0 | Linux の SCMI は ms 単位の遅延を許容する（DOC、mailbox の 30 ms timeout）。制御とデバイスの ISR は処理途中の IRQ57 にも割り込める（STATIC）。IRQ53 は Lost 公開前の共有窓アクセス可能区間を延ばさない（STATIC、実機観測は割り込みの根拠表） |
| 2026-10-23 | 新リポジトリで作る。旧スタンドアロン系列は別名のリポジトリに退避 | PoC の診断コードと feature を持ち込まない |
| 2026-10-23 | RTOS を載せない | RPMsg を外すと必要性がない |
| 2026-10-23 | Linux はカーネル内部 API に依存しない（DT + ユーザープロセス） | カーネル版ごとの変化に追従しない |
| 2026-10-23 | proc0 / proc1 は 1 イメージ | コア間の共有データ受け渡しのため |
| 2026-10-23 | 宣言は `[package.metadata.rp1]`、ローダーは `.note.rp1` を読む | 別ファイル不要、ビルド前に宣言が存在する |
| 2026-10-23 | コア別の関数・static とグローバル変数の両コア到達はビルドエラー | 1 イメージの安全性 |
| 2026-10-23 | ローダーは SD / TFTP を通常の起動の形のまま扱う | 素直な構成 |
| 2026-10-23 | 最初の API 案を了承: コアごとの資源引数、proc1 の明示的な起動、型付きの共有データ、固定長のメッセージ、v0.1 の blocking / try API。`log!` を v0.1 に入れ、UART0 専用。RP1 が UART0 を所有しない構成で `log!` を使えばエラー | ユーザー判断 |
| 2026-10-23 | Linux の DDR を共有メモリにし、`ring` / `channel` / `block` から選ぶ。block は外付け RAM（遅く大きいメモリ）を兼ねる | ユーザー要望・提案 |
| 2026-10-23 | 「PCIe 初期化中に SRAM が不定」は記憶違いと確認。実機でも問題なし（§3.4） | ユーザー確認 + HW |
| 2026-10-23 | Linux 用の DT 調整は rp1-build が overlay として生成し、ELF に入れてローダーが最後に当てる（libfdt）。ローダーは当てた後の DTB の衝突も検査 | ユーザー提案・指摘 |
| 2026-10-23 | クロックは RP1 が SCMI で管理する（`clock.authority = "rp1"` が既定）。Linux に任せると、Linux から見て利用者のいない RP1 専用ブロックのクロックを `clk_disable_unused` が止めるため | ユーザー判断 |
| 2026-10-23 | 誤用はリンク後に検出するのではなく、型と配置で書けなくする（§5）。v0.1 では到達解析をしない | ユーザー指摘 |
| 2026-10-23 | config.txt と cmdline.txt を成果物（起動一式）にし、必ずそれを使う。ローダーがハッシュを照合する | ユーザー提案 |
| 2026-10-23 | v0.1 の範囲を絞る（§8.1） | ユーザー許可 |
| 2026-10-23 | ローダー: 大きなファイルは VPU ファームに束として読ませる。config.txt の使用は束と cmdline のハッシュで確かめる。失敗時は公式ブートローダーの BOOT_ORDER の規則に従う（loader.md） | ユーザー判断 |
| 2026-10-28 | v0.1 の `clocks::Authority` は PLL / clk_sys を書かず、EEPROM 段の RP1 ファームが残した状態（PLL_SYS 1 GHz・PRIM 5×1、CLK_UART = XOSC/1）を読んで照合する（`adopt`）。違えばエラー | 冷起動から 200 MHz にする手順は PoC でも実機未確認（PoC は同じ組を読み取りで受け入れていただけ、HW）。未確認の書き込みを既定経路にしない |
| 2026-10-28 | v0.1: rp1-mailbox/SCMI kept; proc1→Linux events by polling; alternate host IRQ path is an open TODO (hwirq58 is owned by rp1-mailbox, verified HW 2026-10-28)。overlay は mailbox と SCMI に触れず、UIO ノード（link・GPIO INTF）は interrupts を持たない。無効にするのは OpenAMP remoteproc だけ。`gpio-reserved-ranges` は基の DT の予約と宣言ピンの和にする（Linux に渡るピンを増やさない、`cargo rp1 check --dtb` で照合） | SCMI クロック権限は必須（上の 2026-10-23 の決定）なので transport を奪えない。UIO は hwirq58 を共有できず -EBUSY（HW、Codex A）。ポーリングのドアベル RTT は約 4 µs（HW、§6.1） |
| 2026-10-28 | 上の `adopt` だけの決定を訂正する。PoC ローダーは RP1 を I2C でリセットしてから起動するので、v0.1 のファームは冷状態（PLL_SYS リセット中、CLK_UART 停止、UART0 リセット中、PCIe エンドポイント未設定）から始まる。`rp1_hal::cold` で PoC ファームと同じ手順（PLL/PRIM/CLK_UART、エンドポイントクロック、PCIe state 1..5、SYSCFG）を実行してから `adopt` で照合する。Linux の brcm-pcie probe の PERSTn でエンドポイントが既定値に戻るので、proc0 が `EndpointService` をポーリングして DBI 設定を再適用する | HW（2026-10-28）: adopt だけでは UART0 無出力・LinkTimeout。移植後はリンク 12.4 ms、PERSTn 後の再設定 105 µs、Linux の rp1 が probe し、ドアベル RTT は 1000 回で p50 5.87 / p99 5.95 / max 32.7 µs |
| 2026-10-28 | `.bss` は PT_LOAD に含めない（`:NONE`）。各コアが起動時に自分の DSRAM で 0 にする | ローダーは p_paddr から p_memsz を展開し重なりを拒否するため、DSRAM に再配置した `.bss` の memsz が共有 SRAM の LMA に被る（STATIC、PoC ローダーのコード） |
| 2026-10-28 | SCMI クロックサーバー（`rp1_hal::scmi`）: Base + Clock 2.0、mailbox ch0 + shmem `0x2000_d7c0`、proc0 のループでポーリング。`Authority::adopt` が `scmi::Service` を返す。公開クロックは uart_apb(0)・uart(1) で、どちらも RP1 所有（固定レート・常時オン）。RATE_SET の別レートは DENIED、CONFIG_SET は Linux の投票だけ記録しレジスタを書かない | HW（2026-10-28、cold boot 2 回）: arm-scmi が probe、serial@34000（ttyAMA1）が probe。`clk_ignore_unused` を外した cmdline で `clk_disable_unused` が uart/uart_apb に CONFIG_SET disable を送っても UART0（clk_uart）は出力を続けた。RATE_SET の拒否は STATIC（単体テスト）のみ、Linux の pl011 は rate を変えに来ない（HW） |
| 2026-10-29 | PERSTn 後のエンドポイント再設定は PoC の transaction 契約ごと移す（`rp1_hal::cold::reconfig`）。各アクセスの前に READY・selector・PERSTn-low からの 5 ms 期限を確認し、書き込み後に失敗したら以後の PERSTn では書かない（Poisoned、冷起動でのみ回復）。PoC の「proc1 はリセット中」の確認は、proc1 が動く前提のため `EndpointService::new` の排他条件（selector/DBI/outbound window に他のコードが触れない）に置き換える。あわせて ELF 検査は pc 相対のリテラルを非書き込みセクションからだけ畳み込み、`cargo rp1 check --dtb` は最終 DTB を note と照合する。`clock.authority = "linux"` はビルドエラー | 外部レビュー（#1〜#4/#6/#7/#9/#10）。HW（2026-10-29）: 再設定 597 µs（旧 104〜110 µs、期限 5 ms 内）で Linux の rp1 が probe、SCMI・ttyAMA1・ドアベル・shm 一式が成立。故障注入はホスト試験（STATIC） |
| 2026-10-28 | 束案は成立（HW: ≥32 MiB、約 2.9 MiB/s、配置は /chosen から読む、bootargs はトークン照合）。DTB に残りの BOOT_ORDER は無いので、失敗時の次の方法は set_reboot_order か EEPROM の BOOT_ORDER で決める（loader.md §3） | HW（2026-10-28） |
| 2026-10-28 | PoC ローダーの遅さの主因は TFTP ではなくソフトウェアの gzip 展開（約 18 s）と SHA-256（約 15 s）。I2C 約 3.4 s。旧記録の「initramfs に 36 秒」は誤帰属（loader.md §0） | 実機ログ + コード |
| 2026-10-28 | hwirq58 は rp1-mailbox が専有し UIO と共有できない（HW）。mailbox・SCMI・remoteproc を disabled にすれば UIO が取れ、IRQ 往復 p50 71 µs（ポーリングは 66 µs。M3 の処理時間の内訳は HYP）、通知ごとに空振り 1 回（HW）。SCMI クロック（既定）と両立しないので v0.1 は mailbox/SCMI を残してポーリング（feat/v0.1-core の決定と同じ） | HW（2026-10-28） |
| 2026-11-05 | proc1 → Linux の割り込みの vector を 57（PROC_MISC、源が未特定）から 29（TIMER アラーム 3）に変える。源は `TIMER.INTS` bit 3 で、`host_irq` が `TIMER.ALARM3` を所有し（他の所有は E3）INTE/INTF を立てないので常に 0。Linux の DT に hwirq 26..29 の利用者は無い。仕組み・往復の数値は 57 と同じ | HW（2026-11-05、cold boot 2 回）: INTF bit 3 で 1 回起床・bit 2 で 0 回、源を立てたままのパルスは 10 ms の見直しで全数回収、往復 p50 8.6〜9.7 µs、SCMI・rp1-mailbox・UART1 不変。STATIC: 標準 DTB + overlay |
| 2026-11-04 | proc1 → Linux の割り込みは MSI-X vector 57（PROC_MISC、Linux のドライバ無し）の `MSIX_CFG.TEST` パルスを rp1 の子の generic-uio（`rp1:irq`、エッジ）で受ける。hwirq58・mailbox・SCMI は変えない。PROC_MISC の源（未特定。mailbox PROC_EVENTS ch0/ch3 は HW で否定）を制御できるまで不安定機能（宣言 `host_irq = true` + feature `unstable-host-irq`）とし、`HostIrq` の所有は 1 つ、受け手は上限付きの待ちで見直す。往復 p50 約 8.5 µs、p99 約 11 µs（ポーリングは p50 2.4 µs）。低遅延の通路はポーリング、待ち時間に CPU を使いたくない通路は IRQ | HW（2026-11-04、cold boot 2 回、各 2000 + 5000 回） |
| 2026-10-29 | ローダー rp1boot v0.1: stable Rust（build-std なし）、DTB と overlay は純 Rust の `rp1-dt`（libfdt と同じ意味、`cargo rp1 check --dtb` と共用）、束は非圧縮 Image を入れてローダーで展開しない、EL2 で恒等写像のキャッシュを有効にしてから SHA-256。PCIe RC には触らず、RP1 の冷起動は Linux の最初の PERSTn 解除を最大 20 s 待つ。失敗は UART10 に理由を出して停止 | HW（2026-10-29、cold boot 2 回 + 負例 1 回）: 電源 → `~ #` 約 31 s（PoC 84〜87 s）、ローダー 1.1 s、dual-core・SCMI v2.0・ttyAMA1・ドアベル・SHM_PASS 成立。束の 1 bit 破損を拒否（loader.md §6） |
| 2026-10-29 | ライブラリのホットパス（ring の push/pop とバッチ版、SCMI・PCIe エンドポイントの poll の空振り判定）を既定で ISRAM に置き、冷たい経路は `#[rp1_rt::cold]` で共有 SRAM に残す。ring に `push_slice` / `pop_into` を追加。v0.2 の自動配置（共通 ISRAM イメージ分）を `cargo rp1 build` として実装 | HW（2026-10-29、cold boot 2 回）: M3 は約 50 MHz で、共有 SRAM の命令取得が ring の律速。Linux→RP1 0.345 → 5.30 MB/s、RP1→Linux 0.763 → 4.58 MB/s（バッチ）。RP1→Linux は posted 書き込み 0.54 µs/語が律速 |
| 2026-10-29 | 上の 2026-10-28「PLL / clk_sys を書かない」を改める。`clocks::Authority::init`（旧 `adopt`）が、`cold::clocks` でロックした PLL_SYS（1 GHz /5 /1）へ clk_sys の mux を切り替える（CLK_SYS_CTRL.SRC=2 のみ書き、CLK_SYS_SEL=4 を待つ。DIV_INT=1 と PLL の組を事前に確認、200 MHz 以外は不可）。`Clocks` はレジスタから読み戻した値で、I2C の SCL カウントは clk_sys から計算、UART/log は clk_uart を読む。レジスタ待ちは 1 MHz タイマーで 10 ms | HW（2026-10-29、cold boot 2 回）: SysTick 200.1 / 199.9 MHz、SEL=4。I2C SCL 100.1 / 400.0 kHz（ESP32 RMT）。バッチ ring RP1→Linux 4.41 → 14.14 MB/s、Linux→RP1 5.57 → 22.20 MB/s、ドアベル p50 4.43 → 2.32 µs。SCMI の uart 50 MHz / uart_apb 100 MHz は clk_sys と独立（PLL_SYS PRI_PH、DOC clk-rp1）で変わらない。PoC で実機確認済みの手順（2026-10-22）の移植 |
| 2026-10-29 | `.rp1.dtbo` は標準のボード DTB（`bcm2712-rpi-cm5l-cm5io.dtb`）に当てる。SCMI（`/firmware/scmi`、mailbox ch0 + `sram` 配下の shmem `scmi@d7c0`）と `rp1_uart0..5` の SCMI クロックを overlay が自分で足し、clk-rp1・標準 RP1 ファームのクライアント（同じ mailbox ch0）・clk-rp1 か標準ファームが必要な有効ノード（adc/eth/dma/pio/usb0/usb1）・予約線の利用者（led_pwr、cam0_reg、RP1 の hog）を無効化、`pcie2` に tperst 20 ms。OpenAMP は path で disabled（標準 DTB では空の disabled ノード）。`device_tree=` と PoC の基準 DT（rp1-base.dtb）は廃止。最終 DTB 検査に「有効な hog・gpio 利用者が予約線を使う」を追加 | HW（2026-10-29、cold boot 2 回）: rp1boot が標準 DTB に overlay を当てて検査通過（2 ms）、dual-core・Spsc 42・SCMI v2.0・ttyAMA1・clk_disable_unused 後も UART0 継続・ドアベル・SHM_PASS・I2C（ESP32、100k/400k）成立。最初の起動で led-pwr/cam0_reg が -EINVAL（予約線）→ 無効化して解消。rp1-dt の結果は fdtoverlay と一致（実 ELF と標準 DTB、STATIC） |
| 2026-10-29 | ADC を宣言できるようにする（`peripherals = ["ADC"]`、OWNERSHIP 64）。宣言されたブロックの Linux 種別クロック（v0.1 では clk_adc）は RP1 が「保持」: SCMI は実状態を報告するだけで、別レートは DENIED、CONFIG_SET は投票のみ。`linux_blocks` はそのリセットと generator に触れず、overlay が `rp1_adc` を disabled にする。ドライバはポーリングの単発変換（`docs/adc.md`） | HW（2026-10-29、cold boot ×3）: 変換・温度センサー成立、Linux の clk_disable_unused と CONFIG_SET(adc, off) の後も clk_adc 継続・変換成功、既存の目印も成立 |
| 2026-10-30 | proc1 に宣言した ADC / I2C / UART の `Clocks` は、proc0 の `clocks::Authority::init` が成功時に rp1-hal 内部の `.shared` セルへ公開した値を `Clocks::from_proc0(&Proc1)` / `wait_from_proc0` で受け取る（周波数→ready の release store、acquire load、RMW なし）。`Clocks` を任意の値から作る経路は増やさず「init が走った証明」の意味を保つ。`Message` 化や利用者宣言の共有セルは採らない（宣言漏れでコア別 DSRAM に置かれる誤用を防ぐ） | STATIC: `lab/ping-firmware`（当時は `examples/dual-core`）が proc1 で ADC と I2C1 を init してビルド。HW は lab の shm-firmware（ADC を proc1 へ移した回帰）で確認、結果は実行ノート |
| 2026-10-30 | SPI マスターを追加（`peripherals = ["SPI0"]` など、OWNERSHIP 16+n）。bank 0 のマスター SPI0/1/3/5（rpi-cm5。SPI2 の MISO は Linux UART1 の GPIO1、SPI4/7 はスレーブ専用、SPI6/8 は bank 0 外）。クロックは clk_sys（RP1 所有、SCMI で保持・投票しない）を偶数 BAUDR で分周、リセットは CTRL1 bit 10+n。宣言すると overlay が `rp1_spiN` を disabled にし、そのリセットは Linux 用に解除しない。ネイティブ CS は配線せず、`spi::Device` が GPIO を CS にする（`docs/spi.md`） | HW（2026-10-30、cold boot ×2）: 内部ループバックで 1/10/25/50 MHz × 8/12/16 bit 一致、FIFO 64 段、既存の目印も成立 |
| 2026-11-05 | DMA コントローラーを宣言できるようにする（`dma = {}`、OWNERSHIP 65、ボード表の Linux 必須ブロックから外す）。所有時は `rp1_dma` を無効化し clk_dma を SCMI で保持、`dmas` で `rp1_dma` を使う有効なノードは `pwms` と同じく衝突。`rp1_hal::dma` は単一ブロックの mem-to-mem（ポーリング完了）で、M3 アドレスはデータシートの 40-bit 写像で変換する（SRAM `0xC0_2000_0000`、ATU 窓 `0x80_0000_0000`、ホスト物理 `0x10_0000_0000 + p`） | HW（2026-11-05、cold boot）: SRAM→SRAM と SRAM→Linux DDR（ATU 窓・直接写像の両方）が全語一致。DDR へは 64 KiB ブロックで約 200 MB/s、CPU の posted 書き込みは約 8.5 MB/s（docs/dma.md） |
| 2026-11-16 | 割り込みの線は、実機で「源を立てるとその線の NVIC pending bit だけが立つ」と確かめたものだけを `IRQ_VERIFIED` に入れて公開する（未確認の線は出さない。`docs/declaration-and-note.md` §1.3.1）。I2C0/2/3・SPI1/3・PWM1・ADC_FIFO を追加。IO_BANK1/2 は届くがピンが Linux のものなので出さない。I2C/SPI の RP1 出力イネーブル `+0x108` はドライバの `enable_interrupt` が開け、`free` / `abort` が閉じる | HW（2026-11、掃引 2 種のイメージで各 2 起動、9 本すべて同じ結果）。`+0x108` 閉で 0/3、開で 3/3（HW） |
| 2026-11-24 | PERSTn 後のエンドポイント再設定（`cold::EndpointService`、`cold::reconfig`）を削除する。init の後の PERSTn は IRQ53 の検出器が `PLAT_PCIE = Lost` / `SHM_STATUS = SHM_WINDOW_LOST` として報告するだけで、回復は RP1 の再ロード。proc0 のループは何も poll しない | init の後の PERSTn からは回復しない（規則 L1）。再設定は outbound の shm 窓を戻さず、DBI・selector を proc0 のループから書くので SHM の窓公開との排他が要った（STATIC）。検出の経路は HW 未確認 |
| 2026-11-24 | 状態語の `ABI` を `RL` 版 3 にする（`PLAT_PCIE` / `PLAT_SCMI` を版に含める）。解釈は rp1-proto の `PcieState` / `ScmiState` に置き、rp1-hal と rp1-linux が共用する。rp1-linux は版の違うファームをその版を書いたエラーで拒む | 版 2 の読み手は 0x48 / 0x4c を解釈しない。読み手が新しい語を解釈できるかを `ABI` で分かるようにする（STATIC） |
| 2026-11-28 | 初回検証では SPI2 / SPI5 のポーリングを継続した（`docs/interrupts.md` §4） | HW（cold boot 2 回）。proc0 で IRQ21 / IRQ24 の配線と内部ループバックでの IRQ 待機を確認。Linux 起動中の全パッド一致が不成立。SPI2 の早期 1 MHz flush は SCMI の重複を差し引いて 5 µs となり、上限 3 µs を超過 |
| 2026-11-28 | SPI2 / SPI5 の IRQ を proc0 に公開する（`docs/interrupts.md` §4） | HW（優先度変更後、cold boot 2 回）。SPI2 は IRQ21、SPI5 は IRQ24 だけが新たに pending。54 パッド一致、期限切れと再アームを確認。計測区間内の SCMI 活動なしで各 18,000 flush の残差は最大 3 µs（上限と同値） |
| 2026-11-28 | SCMI 負荷下の SPI2 `with_scmi_deferred` 初回評価は **FAILED**。1 MHz で 9,000 flush 中 4,543 件が 4 µs（上限 3 µs） | HW。SPI5 は 3 µs、両方とも保留区間内の IRQ57 入場は 0 回。別のサイクル計測で SPI2 の 3 / 4 µs 群は最後の BUSY 観測から復帰まで平均 510 / 511 サイクル。TXEI の thread-mode 観測 tick の 8 tick 後をアラームに使っていたため、BUSY に対する起床位相が別の boot で約 170 サイクル早まった。1 µs タイマの量子化でほぼ同じサイクル数が異なる残差になった。元の FAILED 行への適用は HYP（サイクル印なし）。 |
| 2026-11-29 | SPI flush の初回アラームを 1 tick 早める。毎回のアーム直前に BUSY を確認し、再確認間隔は SCLK 1 周期を切り上げて最大 3 tick とする | STATIC（ホスト試験）。HW（位相掃引、cold boot 2 回）。SCMI 負荷下の SPI2 / SPI5 は各 boot で 9,000 回の deferred flush を測定し、残差は最大 3 µs、保留区間内の IRQ57 入場は 0 回（`docs/spi.md`） |
