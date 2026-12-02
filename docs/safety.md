# 安全出力（lease なし）

**端子が safe になることと、機器が止まることは別。** この文書の時間は「最後に正しく動いた事象から、宣言した端子が safe の語になるまで」。
EN が落ちてからモータが止まるまでの時間や惰行はドライバと機械の側の話で、ここでは扱わない。

`[package.metadata.rp1.safety]` を宣言した製品だけが使う任意の機能（設計 §5、改訂 3.1 と a39 の修正）。宣言の無い像には何も入らない（0 B。全 CI 像で確認、STATIC）。
lease（Linux が生きている間だけ出力を許す仕組み、S1b）と PIO dead-man（S2）はまだ無い。今あるのは「RP1 の中だけで閉じる安全出力」。

## 1. 使い方

宣言（`Cargo.toml`）:

```toml
[dependencies]
rp1-hal = { version = "…", features = ["safety"] }

[package.metadata.rp1.proc1]
gpio = [13]                       # EN
pwm0 = { channel0 = 12 }

[package.metadata.rp1.safety]
monitor = "proc0"                 # この core の SysTick が監視、もう一方の SysTick が backstop
owner = "proc1"                   # Safe を作り、駆動する core
progress_ms = 20                  # owner は少なくともこの間隔で service() を呼ぶ
enable = { gpio = 13, kind = "gpio", safe = "low" }
outputs = [{ gpio = 12, kind = "pwm", safe = "low" }]
```

コード（owner の core。PWM は普通に作って `enable()` まで済ませる）:

```rust
let motor = channels.channel0.output(p.pins.gpio12).enable().unwrap();
let mut safe = p.safety.into_safe(p.pins.gpio13, motor).unwrap();
loop {
    // 制御周期ごと（progress_ms 以内）
    if safe.service().state == State::Idle {
        safe.arm_local();
    }
    let _ = safe.drive_local(|| DutyTicks::new(duty));
}
```

長さの比較（正直な数）: `lab/servo-skeleton` の `outputs`（PWM を直接書く）と `safety`（同じ PWM を Safe 越しに書く）の差は、
宣言 8 行（EN の `gpio` 1 行と `[safety]` 7 行）、Cargo feature 1 行、コード 5 行（`into_safe` 1 行、`service` と `arm_local` の 3 行、`try_set_duty_ticks` を `drive_local` に置き換え 1 行）。
`feature = "safety"` が要るのは、宣言の無い像の fault 経路を 1 byte も変えないため（下の §6）。宣言だけして feature を忘れると、生成コードの
`::rp1_rt::status::__REQUIRES_SAFETY` が見つからずにコンパイルが止まる。feature だけで宣言が無いと `__rp1_safety_end` が未定義でリンクが止まる。

`p.safety` は owner の core では `Token<EN>`（`into_safe` で 1 回だけ `Safe<T>` になる）、もう一方の core では `Reporter`（`trip()` と `state()`）。

- `service()`: progress の印（owner がまだ動いている）と準備（監視が arm を提示 → owner が `apply(IDLE)` → `settle()` の後の呼び出しで `PREPARED`）。監視の状態を返す。
- `arm_local()`: いま提示されている arm を要求する（`LOCAL_ARM`）。trip の後は 1 s 以上後の次の提示を待つ。
- `drive_local(f)`: 自分が要求した arm で出力が release されている間だけ `f()` の指令を書く。`PERMIT` を `f` の前と後で読む（d1・d4）。
- `trip()`: この core の trip 報告（latch → DSB → FORCE）。次の監視 tick で Blocked。
- `Safe<T>` は `T` を返さず、`&mut T` も貸さない（`tests/ui_safety`）。`Outputs::apply` は IO_BANK0・PADS_BANK0 を書かない（`outputs_never_write_io_bank0`）。
- `Outputs` の実装: `pwm::Output<…, Running>`（指令 `DutyTicks`、IDLE = duty 0、周期を超える duty は周期に切り詰め、settle = 2 周期、H）、
  `gpio::Pin<N, Output>`（指令 `PinState`、IDLE = Low、settle 0）、それらの tuple（2〜4 個）。PIO の SM 用の実装は利用者が書く（`apply` で SM を止めないこと。
  SM の `stop` は CTRL / PAD を alias で書く）。

## 2. 宣言の規則（E7）

| 規則 | 理由 |
|---|---|
| `monitor`・`owner` は `"proc0"` / `"proc1"`。同じ core も可（警告。§5 の「片コア停止」の行は名乗れない） | 設計 §10 |
| `progress_ms` は 4〜335。監視周期 S = progress_ms / 4（µs で割り切れる） | SysTick は 200 MHz で 24 bit（S ≤ 83,886 µs）、S ≥ 1 ms |
| `prepare_ms`（任意、既定 3 × progress_ms）≥ progress_ms | 準備には 2P + settle + S + M かかる（下）。`into_safe` が足りなければ `Err(PrepareTooShort { needed_ms })` |
| `enable.kind = "gpio"` | EN は RIO で出す。`into_safe` が RIO の OUT（safe の逆）と OE を書き、release までは端子に出ない |
| 各ピンは owner の所有（`gpio` / `pwmN` の channel / `pio` の `pins`）、重複なし | 表の FUNCSEL を宣言から作る |
| `gpio_irq` のピンは不可 | FORCE / RELEASE は CTRL を語全体で書くので、CTRL の IRQ mask を消す |
| どちらの core も `systick = true` 不可 | 両 core の SysTick を監視と backstop が使う |

pad は種類ごとに固定（PWM: 0x63 = IE・8 mA・Schmitt・fast、RIO / PIO: 0x56 = IE・4 mA・pull-down・Schmitt）。FORCE が OD = 0 で書くので、利用者が設定した PadConfig は最初の FORCE で置き換わる。
監視の SysTick は `ProcNResources::new()`（entry の直前）で始まり、最初の tick から表のピンを FORCE する（`Safe` を作る前から EN は safe の語）。

## 3. 動き

```
FORCE   = ピンごとに CTRL 全体 (FUNCSEL | OUTOVER 2/3 | OEOVER 3)、PAD 全体 (OD=0)。EN が先。最後に EN の CTRL を readback
RELEASE = ピンごとに CTRL = FUNCSEL だけ。EN が最後
```

コードは `rp1_proto::safety::gate` と `lease::Watcher`（host の模型が調べたもの、docs/protocol.md §11・§12）をそのまま動かす。HAL が足すのはハードウェアの側
（語の置き場所、MMIO、PRIMASK、時計、表、ピン照合）だけ（`rp1_hal::safety`）。

- **監視**（monitor core の SysTick、優先度 2、周期 S）: `MON_BEAT += 1` → Armed 以外は FORCE → latch・両 core の `STATE`・健康を見て
  Blocked / Idle（提示、1 s に 1 回まで）/ Preparing / release（m2〜m4 を PRIMASK 内）/ Armed。
- **健康**（`healthy()`）: owner の最後の `service()` が P 以内、かつ**ピン照合**: 表の全ピンの CTRL と PAD を読み、tick の開始が Armed なら RUN の語、それ以外は SAFE の語と比べる。
  違えば Blocked（理由 `Conditions`）。照合は「Armed なのに端子は FORCE 済み」（遅れて着いた FORCE、a39 D5）から出る唯一の経路なので必須。
- **backstop**（もう一方の core の SysTick、周期 S）: 自分の未承認の報告がある間は毎回 FORCE。`MON_BEAT` が 4S 動かなければ 1 回だけ trip を報告して、動くまで毎回 FORCE。
  開始時の `MON_BEAT` は 0 なので、監視が backstop より 4S 以上遅れて始まると起動時に 1 回報告する（無害、latch が 1 進むだけ）。
- **core の終わり**（`status::stop`・panic・fault）: 詳細 → `STATE` → DSB → FORCE（`gate::end`、a39 の順）。feature `safety` の rp1-rt が `finish` の中で生成した hook を呼ぶ。
- 語（`LATCH[2]`・`ACKED[2]`・`PERMIT`・`PREP`・`MON_BEAT`・`PREPARED`・`LOCAL_ARM`・progress・`SAFE_STATE`・`TRIP_*`）は共有 SRAM の 1 つの static（`.shared`、resident）。
  RP1 の中だけの語で、wire には載らない（Linux から読めるのは F5 から）。

## 4. 常駐部（C-1）

監視と backstop の handler は `#[rp1_rt::resident(isram)]`、表は `.shared.rp1_resident.*`、語は `#[resident(shared)]`、各 core の状態は `#[resident]`（DSRAM）。
gate・Watcher の関数は `#[inline(always)]` で handler に入るので、handler から常駐部の外への呼び出しは 0（`lab/safe-outputs/static_check.py` が CI で落とす。
`cargo rp1 check` の数には SCMI の handler の分が残る）。fault 経路の hook は rp1-rt の `finish`（常駐部の外）に inline される。

## 5. 保証表（lease なし）

記号: P = progress_ms、S = P/4、M = 監視 SysTick の最大入場遅延、M' = backstop の同じ値、W = FORCE の表の時間（2 store × ピン + readback 1）、W_r = release の m2〜m4。
M・M'・W・W_r は **UNKNOWN**（`lab/safe-outputs` の測定 2 で測る。測るまで数値を名乗らない）。

根拠の印: **model** = host の模型（`rp1_proto::safety::tests`、全 interleaving、STATIC）、**host** = HAL の host 試験（`rp1_hal::safety::tests`、記録した MMIO、STATIC）、
**H** = 前提 H の下でだけ成り立つ（下）、**HW** = 実機で測った（**まだどの行にも無い**）、**UNKNOWN** = 値が無い。

この表の model の行は模型の結果。実機では前提 H（実機で反例なし、証明なし。S1P は UNPROVEN）の下でだけ成り立つ。ピン照合は H に依らない。

| 状況 | 検出 | 上限 | 根拠 | 前提・限界 |
|---|---|---|---|---|
| owner の無限ループ・PRIMASK 固定・lockup | progress | **P + 2S + 2M + W** | model（B6、G4）+ host（`an_owner_without_progress_loses_the_arm`）、H、M・W は UNKNOWN | APB が生きていること。lockup で RP1 が reset するかは UNKNOWN |
| owner の panic・fault・`stop` | `finish` の FORCE | **例外入場 + STATE の store と DSB + W**（release と競合しても。その間の EN は W_r の窓の中） | model（B9）+ host（`a_core_end_stores_its_state_before_the_force`）、H、値は UNKNOWN | fault 文脈は何も待たない。入れなければ S + M + W（監視が STATE を見る） |
| 監視 core の panic・fault・`stop` | `finish` の FORCE | 同上 | 同上 | 同上 |
| 監視 core の停止（trip なし） | `MON_BEAT` | **4S + 2S + 2M' + W** | model（B6、G4）+ host（backstop の試験）、H | owner 側の SysTick が動くこと |
| 監視 core の停止（release 直後、trip 済み） | backstop | **S + M' + W** | model（B1）、H | 報告した core が生きていること |
| trip と release の同時（EN が FORCE の後に一瞬上がる） | m4 | 正常時 **W_r**。監視 core が m2〜m4 で停止なら S + M' + W | model（B2・B5）、H | その間の duty は IDLE。EN だけを見る機器には µs のパルスが見えうる |
| trip（`trip()`、`Reporter::trip()`） | 報告した文脈の FORCE | **W**（報告から）。arm は次の tick で Blocked | model（B1・B7）+ host、H | — |
| 古い指令が release で出る | p1 / p3 | 出ない（release の前に IDLE が settle 済み） | model（B4）、settle = 2 PWM 周期は **H** | settle の値は S1b で測る |
| 別の arm の指令 | d2・d4 | 書かない | model（B3・B3b）+ host | — |
| 1 回の誤書き込み（IO_BANK0 / PADS、表のピン） | ピン照合 | **S + M + W**。その間は誤った出力が出る | host（`the_pin_audit_*`）。H に依らない | 表のピンだけ |
| 「Armed なのに端子は FORCE 済み」（遅れて着いた FORCE） | ピン照合 | 次の tick（S + M）で Blocked | 模型の記録 trace（a39 D5）+ host、H に依らない | 安全側（端子は safe）の食い違い |
| 別の主体が出力レジスタを書き続ける | ピン照合 | **上限なし**（毎 tick FORCE しても、また書かれる） | — | — |
| 優先度 0 / 1 か PRIMASK の暴走で両 core の SysTick が飢餓、APB / PCIe の bus stall、両 core 停止 | なし | **上限なし** | model（B8: 2 core 停止は反例が出る） | dead-man（S2）か外部 watchdog |
| Linux の停止 | なし | 対象外 | — | lease（S1b）まで |
| 電源投入 → 監視の最初の tick、RP1 reset 中 | なし | pad は reset 時 OD = 1（DS 表 21、DOC）。レベルは pull / 外付け抵抗次第 | DOC | 最初の tick 以後は FORCE |
| driver の開始 → 次の FORCE（`into_safe` の中か監視の tick） | なし | ≤ S（監視の tick）。EN は RIO を `into_safe` が書くまで端子に出ない | STATIC | PWM・PIO の端子はこの間 driver の出力（設計 §5.5 の L1） |
| clk_sys / PLL / XOSC 停止 | なし | 上限なし | — | 最後の出力が続く見込み（I） |
| 誤った duty・目標 | なし | 防げない | — | 利用者の上限検査 |
| 監視と owner が同じ core | — | 「片コア停止」の行（owner と監視の停止）は名乗れない | — | build が警告 |

**前提 H**（a39、a51 §4。`docs/protocol.md` §12）: APB の readback でその core の store が完了する、2 core の APB store は readback の順に見える。
m4（B5）・fault と release（B9）・release の窓（B2）・FORCE の readback の意味（B7）は行全体がこの下。B1・B6 は「報告が着く → FORCE が着く」と「readback の時点で FORCE が着いている」の部分がこの下。
B3・B3b・B4 は共有 SRAM の語だけで、「SRAM の store は DSB で完了する」（DOC + HYP）の下。実機の S1P 探針は反例 0 だが位相の被覆が不完全で、H は HW に上がっていない。
そのため S1a は DSB だけに頼る APB の経路を持たず（APB の store の後は同じレジスタの readback）、ピン照合と backstop を必ず含む。

## 6. 0 B（宣言の無い像）

- 生成コードは宣言がある時だけ出る（`rp1::safety`、両 core の `safety` field、SysTick handler、hook）。宣言の hash は `safety` が無ければ変わらない。
- rp1-rt の `finish` の hook は feature `safety`（rp1-hal の `safety` が有効にする）の時だけ。feature は像ごとの cargo の build で決まる。
- `rp1_hal::safety` は feature `safety` の時だけある。
- 確認: base（origin/main）と全 CI firmware 像の handler 同一性（`lab/handler-identity.py --allow-location-lines`）と大きさ（STATIC、実行メモに記録）。

## 7. 試験

| 試験 | 壊すと落ちるもの |
|---|---|
| rp1-proto `safety::tests`（M2a / M2b の模型、変異つき） | gate と Watcher の規則（docs/protocol.md §11・§12）。S1a は模型を変えていない（`gate::fault` を `gate::end` に一般化しただけ） |
| rp1-hal `safety::tests`（12 本、`an_arm_is_offered_prepared_released_and_driven` ほか） | HAL の配線: 語の対応、IDLE → settle → PREPARED、RUN の順、trip、progress、ピン照合、backstop、core の終わりの順、`PrepareTooShort` |
| rp1-hal `safety::tests::outputs_never_write_io_bank0` | `Outputs` の実装が CTRL / PAD を書く |
| rp1-hal `tests/ui_safety/safe_does_not_lend_outputs` | `&mut T` や `T` を返す API |
| rp1-build `safety::tests` | 表の生成（EN 先頭、FUNCSEL、pad）、E7 の拒否、生成コード、宣言の無い時に何も出ないこと |
| rp1-rt `with_safety_the_state_goes_through_the_hook_after_the_details` | hook の位置（詳細の後、STATE の store を hook が持つ） |
| `lab/safe-outputs/static_check.py`（CI の firmware 行） | handler が常駐 ISRAM の外にある、常駐部の外へ分岐する、表が `.shared` に無い |
| 実機 `lab/safe-outputs`（測定 2 と刺激） | §5 の UNKNOWN の値と各行の上限。**未実行** |
