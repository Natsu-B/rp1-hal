# 割り込み

RP1 の Cortex-M3 2 コアでの割り込みの扱い（実装済みの範囲と、その根拠）。
根拠の強さ: HW（実機で観測）、STATIC（コード・生成物・ホスト試験）、DOC（資料）、HYP（推測）。

## 1. 仕組み

各コアは自分の NVIC（外部 64 本）とベクタ表を持つ。RP1 の割り込み源 n は、NVIC の IRQ n と
PCIe MSI-X の vector n に同じ番号で出る（STATIC、regdb）。両コアの NVIC に同じ線が届くことは
TIMER_1・IO_BANK0・SPI0 などで確認した（HW、§4）。公開する線はボード表で両コアに許可している（STATIC）。
どのコアで受けるかは、そのコアの NVIC で線を有効にするかどうかで決まる。

STATIC（`rp1-rt`）:

- `#[interrupt(proc0)]` / `#[interrupt(proc1)]` で PAC の割り込み名にハンドラを付ける。既定で ISRAM に置き、
  `#[interrupt(proc1, sram)]` で共有 SRAM に置く。1 コアに同じ線を 2 回定義するとリンクエラー。
- ハンドラの無い線は既定ハンドラに入り、その線を NVIC で無効にして戻る。`interrupt::unhandled()` が
  最後の IRQ 番号と回数を返す。
- 既定の `interrupt::free` は BASEPRI でそのコアの優先度 2〜7 をマスクし、抜けるときに元の値を復元する。
  優先度 0 の IRQ53 と優先度 1 の fault は利用者の `Mutex` に触れない。
  マスク区間は 100 µs 未満に保ち、コア間のデータは `rp1_rt::sync` の型を使う。
- `critical-section-primask` を選ぶと、システム割り込みも遅れ、区間中の構成可能 fault は HardFault になる。
  その場合、プラットフォームの遅延目標と fault 後のサービス継続は保証されない。panic ハンドラが停止前に
  PRIMASK を解除すれば panic の封じ込めは可能。bare-metal ARM の復元状態は独自実装を含めて `u8`。
- `log!` はハンドラの中ではロックを待たない。取れなければその行を捨てて数える。取れたときは
  UART が空くのを 1 バイトずつポーリングして同期送信するので、長い行はハンドラを長引かせる。

### 優先度

STATIC。数値が小さいほど先に実行される。各コアの NVIC は独立。

| 優先度 | コアと割り込み | 役割 |
| --- | --- | --- |
| 0 | proc0 PCIE_OUT (53) | PERSTn 検出時に共有窓を Lost として公開 |
| 1 | 両コアの構成可能 fault | 終端の記録と封じ込め |
| 2–4 | 宣言したコアの制御 IRQ | 例: 周期アラーム、PWM |
| 2 | 各コアの SysTick（例外 15、SHPR3） | `systick = true` のコアの `fn SysTick()`。優先度 3〜7 の IRQ とスレッドに割り込む。優先度 0・1、同じ優先度 2 の制御 IRQ（先に入った方が終わるまで待つ）、2〜7 を mask する critical section と PRIMASK が待たせる。起動時に両コアで止めて pending を消す（リセットなしで再起動したコアに残った SysTick を取らない） |
| 4 | 所有コアの wait alarm、生成 UART/SPI/I²C/ADC/PWM ハンドラ、所有コアの管理 PIO_0/PIO_1 ハンドラ、raw IRQ の既定値 | deadline 通知とデバイス待機の解除 |
| 5 | ドアベル専用の生成 IO_BANK0 (0) | Linux からのドアベルを ack し、スレッドを起こす |
| 2–5 | アプリハンドラと生成ドアベルが共有する IO_BANK0 (0) | 共用する GPIO に必要な優先度を設定する |
| 6（宣言で 7） | SCMI の担当コアの線: proc0 の PROC_MISC (57)、`services.scmi.core = "proc1"` なら proc1 の IO_BANK1 (1) | SCMI クロック要求を処理して Linux に応答 |
| 6（宣言で 7） | `core = "proc1"` のときの proc0 の PROC_MISC (57) | 中継: 要求ごとに IO_BANK1 `PROC1_INTF` bit 0 を force する。channel・クロック・`PLAT_SCMI` には触れない |
| 2–7 | 所有コアのアプリ独自 IRQ | `Priority::new` で選択。5 はドアベル専用線、SCMI の線（サーバー・中継）と同じ優先度のアプリ線とは相互に割り込めない |

`Priority::control::<P>()` は 2〜4 を検査する。`Binding::set_slot_priority::<P, _, _>(&slot)`
は加えて `P >= CEILING` と同一コアを検査する。複数の Slot を参照するハンドラは全ての ceiling
を満たす。生成デバイス IRQ とその Slot の ceiling は共に 4。
BASEPRI に論理優先度 4 を設定すると、4–7 が保留される。
ドアベル専用線だけを 5 に固定する。共用線は全ての GPIO 要因に対して 1 本のため、
アプリは必要な最も高い優先度を開始前に設定する。アプリハンドラが使う全 Slot の ceiling を
満たすようにする。例えば優先度 2 の GPIO ハンドラが使う Slot の ceiling は 2。
リンクの起床を SCMI（6）より先に処理するため、共用線の設定範囲は 2–5 とする。
共用線では Linux のドアベルも GPIO と同じ優先度で処理する。1 回のディスパッチの処理量には
上限があるが、割り込みの到着頻度は Linux 側に依存する。通常のクライアントは RP1 が待機を
arm するごとに高々 1 回鳴らす。頻繁に鳴らされると、そのたびに下位の制御・デバイス IRQ が
割り込まれる。長い GPIO ハンドラも同じ線のリンク起床を遅らせる。厳しい時間制約のある GPIO は、
リンクを持たないコアに配置する。
生成ドアベルの ack はデバイスの Slot を参照せず、デバイスの優先度と ceiling は引き続き 4。
起動 ticket の publish と MSI-X パルスは BASEPRI 2 の既存の区間内で直列化する。
Linux 宛て MSI-X は RP1 NVIC の IRQ を増やさない。

IRQ53 は優先度 0 で PCIe エッジ配送を止め、`SHM_WINDOW_LOST` を発行する。
Lost 公開前に新規アクセスを許す区間を伸ばさないため、制御 IRQ より上に置く。
Lost はソフトウェアの利用停止通知で、IRQ53 は outbound iATU を書き換えない。
窓公開時の短い PRIMASK 区間は IRQ53 も保留する。新しいホストとの復旧には RP1 の再ロードが必要。

STATIC。SCMI を処理するコアは宣言で選ぶ（[宣言 §1.3.3](declaration-and-note.md#133-scmi-の担当コア)）。既定では proc0 が
IRQ57 内で全処理する。`core = "proc1"` では proc1 が IO_BANK1 の線で全処理し、proc0 の IRQ57 は中継だけをする
（命令数は要求あり 31、常駐 ISRAM 110 B、`lab/scmi-latency/count.py --relay`・`lab/scmi-relay/static_check.py`）。
中継にするのは、IRQ57 が proc1 に届かないため（HW、2026-12-01、2 回の起動）: proc0 が開けたゲート `0xf8000008` を
proc1 も 1 と読んだが、Linux が SCMI 要求を 360 件発行した後も、proc1 の NVIC で IRQ57 の pending bit（ISPR1 bit 25）は
0 のままだった（各起動で発行の前と後に proc1 が読んだ値。proc1 はこの線を有効にしていない）。この確認に使った読み取り専用の
像はツリーに無い。
どちらのコアでも、同じ優先度と下位の線、スレッドはサーバー（中継）の 1 回分を待ち、優先度 0〜5 は割り込める。
panic・fault で止まったコアは自分の SCMI の線（proc0 は 57、proc1 が処理するときの proc1 は IO_BANK1）を、有効で実行中でなければ優先度 1 に上げて応答を続ける。
中継の各入場は最後に mailbox を読んでから例外復帰するまでの間に来た要求を自分では拾えない。拾えるのは、IRQ57 の
入力がレベル（復帰時にまだ立っていれば再 pend）かエッジ（実行中の立ち上がりも NVIC が pend として保持）であるとき。
RP1 の IRQ57 がどちらかは文書に無い（HYP。host model `relay::tests` は両方で取りこぼし 0、実行中の立ち上がりを捨てる
入力では取りこぼす）。ソフトでは閉じられない窓で、取りこぼしは Linux の SCMI timeout として現れる（実機行 R7-dmesg）。
proc1 が処理するとき、proc1 の `wait_timer` のアラーム線は `main` 前の起動の待ちにも使う。

### SCMI の処理時間と占有

STATIC。担当コアは割り込み 1 回につき高々 1 件を処理する。イベントを ack し、共有 SRAM の要求を検査して
クロックを読み書きする。応答を書いてから channel を FREE にし、要求に応じて Linux に通知する。最後に計数と
`PLAT_SCMI` を更新し、保留中のイベントを再確認する。空入場や重複ではクロック処理と応答を省く。

HW（2026-12-08、cold boot 2 回、`lab/scmi-preempt`、proc1 は WFE）。Linux からのクロック要求 1 件は、proc0 の
スレッドと実行中の優先度 7 のハンドラを p50 で 5.350〜9.765 µs 止めた（要求の種類による）。起動時のクロック列挙では
1 件 3.315〜8.895 µs。全要求の上限ではない。詳細は [SCMI preemption evidence](evidence/scmi-preempt.md)。

STATIC。Linux は起動時に SCMI クロックを列挙し、その後は SCMI 経由のクロック参照や設定が必要なときに要求する。
このクロック経路に周期的な要求はない。計数した起動では起動バッチ終了から負荷直前の `COUNTS` まで要求数が
増えなかった（HW）。長時間の無負荷トレースは採っていない。

HW（2026-12-02 と 2026-12-04、`lab/scmi-relay` の R2b / R2c 計数像）。proc1 のサーバーと proc0 の中継を
それぞれ 200 MHz の SysTick で挟んで測った。占有値は滑る 1 ms に開始したハンドラ本体の全区間を合計した最大
（計時分を含み、例外の入口・復帰と計装の前後処理は範囲外。窓の端で区間を切らない）。proc0 のスレッドはコマンドを
待って共有 SRAM を読み続ける。表の WFE / SRAM は proc1 自身のスレッドが WFE で待機 / 共有 SRAM で busy の条件で、
そのスレッドは割り込み中は止まる。

| 計数像 | Linux 起動バッチの要求数 | 起動時の proc1 最大（サイクル） | ストレス負荷時の proc1 最大（WFE / SRAM、サイクル） |
|---|---:|---:|---:|
| R2b 起動 1 | 56 | 84,336 | 23,797 / 23,799 |
| R2b 起動 2 | 56 | 81,375 | 23,798 / 23,802 |
| R2c 起動 1 | 60 | 67,124 | 23,203 / 23,213 |
| R2c 起動 2 | 56 | 86,049 | 23,203 / 23,205 |

ストレス負荷はラボが Linux の `clk_summary` を連続で読むもの。Linux のトレースでは `RATE_GET` の開始が
最も密な 1 ms に 12 件あった。proc1 の計時区間の要求あたりの最大は各バッチで 2,229〜2,299 サイクルだった。
起動時の proc1 のピーク窓には各要求の種類を記録していない。どちらの負荷も、担当コアの設計上限「任意の 1 ms で
SCMI が 20,000 サイクル以下」を満たさなかった。要求の処理頻度を制限する仕組みはない（STATIC）。ラボは
`S1-occ` を引き続き `INHERITED_FAIL` として報告する（DOC / STATIC）。各値はこの像と負荷での観測値。

HW（2026-12-01、`lab/scmi-latency`、短縮後の proc0 直接応答像、診断）。この像の相手は proc1。起動バッチは
両条件とも 56 件で、下表の起動時ピーク窓に開始した計時可能な要求は WFE で 39 件、共有 SRAM で 37 件だった。
以下は IRQ57 本体の計時分を引いた値。`RATE_GET` が主な APB read 数の行は中央値、その他は要求別の最大を示す。

| 要求または計時行（サイクル） | 相手コア WFE | 相手コアが共有 SRAM で busy |
|---|---:|---:|
| `RATE_GET` を含む APB 4-read 行（中央値） | 1,048 | 1,801 |
| `RATE_GET` を含む APB 10-read 行（中央値） | 1,280 | 2,134 |
| `CLOCK_ATTRIBUTES`（最大） | 1,783 | 3,031 |
| `RATE_DESCRIBE`（最大） | 1,571 | 2,727 |
| `CONFIG_SET`（最大） | 1,350 | 2,266 |
| `RATE_SET`（i2s への試験要求、最大） | 1,923 | 3,256 |

HW（2026-11-30、Linux の SCMI 負荷、1 µs 分解能）: IRQ57 の入口から出口までの最大は、計数した 2 起動で
29 µs と 32 µs、診断の 1 起動で 33 µs。2026-11-29 の像で 34 µs、2026-11-28 の SPI3 の計装像で 39 µs も観測した。
ハンドラを挟むタイマの差で、途中に入った上位 ISR の時間を含む。実行時間そのものではなく、上限の保証でもない。
これらは要求の処理を短くする前の像の値。短くした後の像は下の診断で 1 回だけ測った。
STATIC: 命令数（`lab/scmi-latency/count.py`、qemu-arm、レジスタは正常値。前は `instructions-former.txt`、
今は `instructions-current.txt`、同じディレクトリ）は RATE_GET が Linux 用の生成器で 324 から 136〜139、
固定クロックで 310〜428 から 135〜161、CLOCK_ATTRIBUTES が最大 762 から 234、RATE_SET が除数の境目の周りの
rate で最大 657 から 346。IRQ57 は時刻と統計用のタイマを読まない。
STATIC: 固定クロックのレジスタは 1 要求につき 1 回ずつ読む。以前の 2 度読みを外したので、読んだ後に変わった
レジスタは同じ要求の中では検出せず、同じクロックへの次の要求で報告する。

HW 診断（2026-12-01、計数した実行ではない。`lab/scmi-latency` の前後の像を各 cold boot 1 回。サイクル数は
proc0 の SysTick が clk_sys の 200 MHz で進むとした値）: 占有の上限「任意の 1 ms で IRQ57 が 20,000 サイクル
以下」を、短くした後の像は満たさない。上限は変えていない。

| 任意の 1 ms の IRQ57（サイクル） | 相手コア WFE | 相手コアが共有 SRAM で busy |
|---|---|---|
| 後、起動時に Linux がクロックを調べる間 | 51,049 以上（超過） | 83,261 以上（超過） |
| 後、`clk_summary` 連続読みのストレス負荷 | 13,334（上限内） | 22,581（超過） |
| 前、起動時に Linux がクロックを調べる間 | 105,963 以上 | 146,344 以上 |
| 前、`clk_summary` 連続読みのストレス負荷 | 28,222 | 47,565 |

保存済みデータの再解析では、各像の起動バッチで SysTick の周回数を確定できない 2 件を除いた。
記録はレイアウト v2 で、バッチの長さとアラーム出口の tick を持たない。数値は各バッチが 35.8 分未満、アラームの
配送が 41.9 ms 以内とした値で、現在の `analyse.py` はこの記録を最良でも UNDECIDED と判定する。起動時の占有は下限値で、起動後の行は両像の各条件の最大値。

同じ診断で、短くした後の像では、計時できた RATE_GET と CONFIG_SET の APB 4/5/10-read 行が上限内だった（Linux 用の
生成器の RATE_GET p99 は WFE 1,086、SRAM 1,847。固定クロックの RATE_GET 最大は 1,293 / 2,170）。
6-read の PWM CONFIG_SET（ID 8/9）は両像とも 0 件。表の RATE_SET と CLOCK_ATTRIBUTES の最大も、全要求の上限
3,200 / 4,800（WFE / SRAM）を満たした。優先度 2 のアラームの重なりの差の最大は 56（上限 200）。Linux が
トレースした 12,000 応答は 4 像とも誤り 0。
未証明: 親が 2 つの生成器（dma、eth）への RATE_SET は 0 件。RATE_SET の刺激は i2s だけで、親が 1 つの最悪の
rate は測っていない。相手コア WFE の位相掃引は、SRAM 条件の像で 400 サイクルの bin に重なりが無かった
（WFE 条件の像では全 bin）。相手コアが SRAM で busy のときの旧目標 p99 1,900 は未達（2,170）。

制御ループの期限に合わせて、次の配置や配送方法を選ぶ。期限を満たすかはアプリの像と負荷で確認する。

- **別のコアで制御する（STATIC / HW）。** proc0 が SCMI を担当するとき、proc1 には SCMI の IRQ が来ない。
  proc1 が担当するとき、proc0 には中継が残る。上の計数像で中継の最大は起動時の 4,070 サイクル / 1 ms。
  共有 SRAM と APB の競合はどちらの配置でも残る。`[safety]` では proc0 が SCMI を担当する必要がある。
  資源が許せば proc1 に制御を置く。宣言は [SCMI の担当コア](declaration-and-note.md#133-scmi-の担当コア) を参照。
- **短い処理を `Scmi::deferred` で囲む（DOC / STATIC）。** 担当コアのマスクされていないスレッドから、短いデバイス
  待機とその直後の処理を囲む。担当が proc0 なら `sys.scmi`、proc1 なら `p.scmi` の `Ok` からハンドルを得る。
  SCMI の線を保留し、通常の出口で配送を再開する。スコープに入るまでの遅延は別に
  見積もる。各スコープは経過時間 2.1 ms 以下、次までに SCMI が実行可能な時間を 100 µs 以上確保する。任意の
  10 ms で、スコープ、割り込みマスク、上位または同優先度の ISR が SCMI を止める時間は合計 2.5 ms 以下とする。
  時間予算はアプリが守り、HAL は入口で実行文脈を検査する。Linux に依存する待ちは外に置く。両コアでサーバーと
  中継を保留すると要求は順に両方を待つ。終端 panic・fault がスコープ内で起きると再ロードまでその線は無効のまま。
  RP1 の応答目標は 5 ms、Linux の mailbox のタイムアウトは 30 ms。
  [Linux SCMI mailbox transport](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/drivers/firmware/arm_scmi/transports/mailbox.c)
- **SCMI より上位の制御 IRQ を使う（STATIC）。** 優先度 2〜4 の制御 ISR は通常の SCMI サーバーと中継に割り込める。
  スレッドと同優先度の ISR は実行中の SCMI を待つ。制御 ISR の応答時間にはマスク区間、同じかさらに上位の ISR、
  共有資源の競合も見込む。スタックには SCMI とそこへネストする制御・デバイス IRQ を含める。

実機ラボは保留スコープ、間隔、スコープの占有時間、IRQ57 の pending からの応答時間と Linux 側の応答時間を検査する。
HW。実機ラボで観測したスコープの最大経過時間は 548 µs。
SCMI の実装が `__with_scmi_masked`（優先度 6〜7）を使うのは保留スコープの入口と統計の読み出し（STATIC）。
proc1 の SPI 負荷試験で記録した 111 µs は、proc0 の観測器がこのマスクの内側で測った最大（+1 tick）。
[SPI の測定条件](spi.md#hardware-proof)（HW、2026-11-30）。

SCMI を proc1 が担当する構成では、proc0 の IRQ57 が中継する。最後の `PROC_EVENTS` read が 0 の後で
Linux が SET すると、例外復帰までその bit は残る（STATIC）。ARMv7-M の NVIC では、入力がレベルなら
復帰時の asserted レベルで再び pending になり、パルスなら active 中の新しい入力で active+pending になる
（DOC、ARMv7-M Architecture Reference Manual の例外状態遷移）。いずれも開いている IRQ57 へ入力が
届けば再入場する。RP1 の IRQ57 入力経路がこの窓の assertion を NVIC へ届けるかは実機未確認（HYP）。

## 2. 所有

STATIC（`rp1-build`、`cargo-rp1`）: 線は宣言で所有したコアにだけ渡る。生成される `ProcNResources.irq` に
`rp1_rt::interrupt::Binding` が入り、参照先の `Line` で NVIC の有効・無効・pending を操作する。周辺側の
割り込みマスクはドライバ（または PAC）で別に開ける。`Line` も周辺のトークンも相手コアには無い。

| 宣言 | `ProcNIrq` のフィールド（`Line` は `Binding` の参照先） |
|---|---|
| `gpio_irq = [..]` | `IO_BANK0: Line<0>` と各ピンの `gpioN: PinIrq<N, CORE>` |
| `doorbell = N` | `IO_BANK0` はドアベル専用なら `FixedDoorbell`、アプリハンドラと共用する生成線なら `SharedDoorbell`。ドアベル自体は `ProcNResources.doorbell: rp1::DoorbellK` |
| raw `pwm0` / `pwm1` | `PWM0: Line<5>` / `PWM1: Line<41>` |
| raw `i2c0`〜`i2c3` | `I2C0: Line<7>`、`I2C1: Line<8>`、`I2C2: Line<9>`、`I2C3: Line<10>` |
| raw `spi0` / `spi1` / `spi2` / `spi3` / `spi5` | `SPIn: Line<{19+n}>` |
| `timer = ["ALARMn"]` | `TIMER_n: Line<{26+n}>` |
| `wait_timer = "ALARMn"` | `ProcNResources.wait_timer: WaitTimer` と自動 TIMER_n ハンドラ |
| UART0〜4 / SPI0〜3・5 / I2C0〜3 / PWM0・1 と同じコアの `wait_timer` | インスタンスの Parts（PWM は Token）が線を所有し、ISRAM のハンドラを生成 |
| raw `uart0`〜`uart4` | `UART0: Line<25>`、`UART1`〜`UART4`: 42〜45 |
| `adc` と同じコアの `wait_timer` | `rp1::AdcParts` が線を所有し、ISRAM の ADC_FIFO ハンドラを生成 |
| raw `adc` | `ADC_FIFO: Line<52>` |

- 生成と ELF 検査は `rp1_build::board::irq_routes_for(core)` を共用する。
- `cargo rp1 check` / `build` は、既定ハンドラ以外のベクタを note の OWNERSHIP と照合する。所有しない線や
  表に無い線にハンドラを置くとビルドエラー。
- 渡さない線: `log` の UART0、`host_irq = true` のときの `TIMER_3`、システム用の PCIE_OUT（53）・
  PROC_MISC（57）・CLOCKS_DEFAULT（59）、IO_BANK1（1）。53 / 57 のハンドラは proc0 のシステムサービスだけが置ける。
  proc1 の IO_BANK1 には、宣言が proc1 を SCMI の担当コアにしたときだけ生成コードがサーバーを置く。

STATIC: `notify = "irq"` の Linux → RP1 リングがあるコアでは、生成された `link.open(&mut irq.IO_BANK0)`
が線を有効にし、共有窓の結果を WFE で待つ。絶対期限が必要な場合は
`link.open_until(&mut irq.IO_BANK0, &mut wait, deadline)` を使う。標準の `IO_BANK0` はドアベルを ack し、
`rp1_rt::send_event()` で両コアを起こす。処理はスレッド側で行い、同じドアベルを使う端点をすべて確認してから
`wait_for_event()` を呼ぶ。`Progress::More` があればすぐにもう一度処理する（protocol.md §3.2）。

同じバンクの GPIO 割り込みを使う場合は `gpio_irq` を宣言し、
`#[rp1_rt::interrupt(procN)] fn IO_BANK0()` で各 `PinIrq` を処理する。
生成ディスパッチャはリンクの force を先に処理し、アプリ側に pending がある場合に
ハンドラを呼ぶ。データ用 force を自分で処理する場合は `custom_doorbell_handler = true`
を宣言し、ハンドラで `doorbell.ack_and_signal()` を呼ぶ。起動用 force は自動で処理される。
共用線の初期値は 4。起動前に `set_priority`（2–5）または
`set_slot_priority`（2–4）を呼べる。リンク起動 API は設定済みの
優先度を保持する。端点をハンドラ内で処理する場合は `try_open` と `raise` で明示的に構成する。

STATIC。通常の共用ディスパッチでは force を最大 2 個検査する（起動用とデータ用）。
データ force が pending の最長経路は、INTF を計 3 回読取り（起動用検査を含む）、
CLR 書込み 1 回、DSRAM のイベント数の読取りと書込み各 1 回、DSB 2 回、SEV 1 回、
GPIO INTS の読取り 1 回の後にアプリハンドラへ渡す。起動時に owner への kick も
pending なら、追加で起動用の CLR・readback・イベント通知が各 1 回と、起動 ticket の
検査・発行が最大 1 回、MSI-X パルスが最大 1 回。どちらもポーリングや再試行は行わない。
この上限は操作数で、MMIO の待ち時間と上位 IRQ の割り込みは実時間に影響する。
GPIO の検査後に新しい要因が立つと、レベル線が次の割り込みを要求する。

STATIC: proc0 の `link::enable_on_request` は Linux の起動用ドアベルを WFE で待ち、
要求を受け取ってから共有窓の初期化期限を計る。Linux のユーザー空間から遅れて接続する
構成では、proc1 の `open` と組み合わせる。起動全体に絶対期限が必要なら、起動用
`IO_BANK0` と `WaitContext`、期限を `link::enable` に渡す。

STATIC（2026-11-27）: 同期待機にはコアごとに `wait_timer` で専有アラームを確保する。
`WaitTimer` が比較と NVIC 線を所有する。アラームの入れ替えでマスクするのはこの線だけ。
待機に入る前に thread mode、PRIMASK、FAULTMASK、BASEPRI、配送線の有効状態を確認する。
別の割り込み源を待つ場合、ハンドラは状態を保持してから `send_event()` を呼ぶ。
`WaitTimer::wait_irq_until` は配送線を確認し、`WaitTimer::wait_until` は別コアからのイベントなどを待つ。
どちらも完了を再確認してから WFE に入り、無応答は一発の deadline IRQ で終了する。
`wait_timer = { alarm = "ALARMn", feature = "name" }` は指定の Cargo feature が有効なときだけ
wait ISR を生成する。他の構成でもアラームは同じコアの raw timer として予約する。
同じコアの UART / SPI / I2C は feature 有効時に `blocking(&mut p.wait_timer)`、
無効時に明示的な polling と raw IRQ を使う。アプリの IRQ ハンドラを使う場合は、
`custom_uart1_handler = true` などで対応する raw IRQ を選ぶ。
同期 I/O はマスクされていない thread mode 専用。ISR では `try_*` を使う。

### GPIO の時刻付きエッジ

**HW**（2026-12-23・24、`lab/gpio-link-scan` の `edges`、GPIO12→22 と GPIO13→23 の配線、proc1）: エッジの順序・要因・レベル、
追い出しの報告、polling と WFE の待ち。時刻の誤差と、proc0 での受信は測っていない（STATIC）。

同一コアに `gpio = [23]` と `gpio_irq = [23]` を宣言する。
次の例では WFE 待ち用に `wait_timer = "ALARM2"` も宣言する。

```rust
use rp1_hal::gpio::{Edge, EdgeCell};
use rp1_rt::interrupt::Priority;

static Z: EdgeCell<23, 1> = EdgeCell::new();

#[rp1_rt::interrupt(proc1)]
fn IO_BANK0() {
    Z.on_interrupt();
    // 同じ線の他のピンや独自ドアベルも処理する。
}

// proc1 のスレッド内。以前の raw 要因は線を開く前に停止する。
let input = p.pins.gpio23.into_input();
p.irq.IO_BANK0.set_priority(Priority::control::<2>());
p.irq.IO_BANK0.enable();
let mut z = Z.start(input, p.irq.gpio23, &p.irq.IO_BANK0, Edge::Both).unwrap();
let result = z.blocking(&mut p.wait_timer).wait_until(end);
let (input, irq) = z.free();
```

バンクを共有する場合、優先度設定とリンクの open は `start` より先に済ませる。
各セルへ優先順に毎回 1 回ずつ転送する。転送漏れはリンク検査で検出できず、IRQ が
再入場を続ける恐れがある。`on_interrupt` はこのコアの IRQ0 で 1 件記録した場合だけ
true を返す。別ピンでは raw API も使える。`start` は割り込みをマスクしていない
スレッドで呼び、失敗時は `into_parts()` で両トークンを回収する。記録はピンを許可する
直前のラッチリセットから始まる。`free` と drop はそのピンだけを停止し、未読分を捨てる。

各ピンで最新 8 件を古い順に読む。`EdgeEvent.at` は ISR で読んだ 1 MHz の 64 bit
時刻（同値もある）、`cause` は直後の STATUS で選択中のラッチ（`Rising`、`Falling`、
両方なら順序不明の `Both`）、`high` はラッチのリセット後に読み直した STATUS のパッド入力。
リセットで失われた遷移も `high` には反映され、読み直し後の遷移は次の割り込みになる。
短いパルスでは立ち上がりでも既に low のことがある。`missed_at_least` は開始時または前回の読出し成功後に追い出した
件数で、u32::MAX で飽和し、読出し成功時だけ精算する。ハードウェアでの合流や
リセット時の取りこぼしは数えられない。物理遷移の正確な時刻や位置は保証しない。

`try_wait()` は待たずに 1 件取得し、空なら `Try::WouldBlock`、競合なら `EdgeError::Busy`。
`polling().wait_until(end)` はスピンし、上例の blocking は専用アラームと WFE を使う。
どちらの待機もマスクなしのスレッドと GPIO ISR が必要。期限切れや i32::MAX µs を超える
期限は消費前に拒否する。受理後は期限時の最終確認で記録があればそちらを優先するため、
時刻が期限より後の場合もある。タイムアウト後も記録は続く。

## 3. 周辺側で開けるもの

| 線 | 周辺側の操作 | 備考 |
|---|---|---|
| GPIO（IO_BANK0） | `PinIrq::enable(Event)`、`force()` | ピンの設定（`into_input` など）は GPIOn_CTRL を書き直してイベントを消すので、`enable` の前に済ませる |
| TIMER | `Alarm::enable_interrupt`、`clear_interrupt` | |
| raw UART | `enable_rx_interrupt` / `enable_tx_interrupt`、`interrupt_status` | UART1 の生成ハンドラは待機に属さない asserted 源をマスクする |
| I2C / raw SPI | `enable_interrupt(mask)`、`interrupt_status`、`clear_interrupt` | 下の `+0x108` を開ける |
| ADC | `adc.blocking(&mut p.wait_timer)` が FIFO の源を管理 | `custom_adc_handler = true` で raw の線とアプリのハンドラを使う |
| PWM | `channel.blocking(&mut p.wait_timer)` がチャネルの reload 源を管理（[PWM](pwm.md#reload-wait)） | `custom_pwmN_handler = true` で raw の線とアプリのハンドラを使う。raw の源を開ける API は無く（初期化で INTE = 0）、PAC の生書き込み |

I2C と SPI の割り込みは、コントローラのマスクの先にある RP1 の出力イネーブル（ブロックの `+0x108`、
`IRQ_EN` = bit 0）を通る。閉じていると、マスクを外した源が立っていても NVIC に届かない（HW）。
`enable_interrupt` はマスクを外した後にこれを開け、`free()` / `abort()` と初期化は全源をマスクしてこれを閉じる
（STATIC、ホスト模型）。同期 IRQ 待機は必要な源だけを有効にし、ハンドラがマスクした後にスレッド側で FIFO を処理する。

Linux に残したブロックには、標準 RP1 ファーム（ブートローダー内蔵）が初期化の最後に全ブロックへ書く
イネーブルの表と同じ値を `linux_blocks::bring_up` が立てる（RMW。表の番地と値は STATIC）。対象は Linux 用に
リセットを解除したインスタンスだけで、宣言したブロックのものはそのドライバが持つ。このうち割り込みの出力
イネーブルと分かっているのは ETH_CFG INTE と I2C / SPI の `+0x108` で、無いと Linux のドライバが割り込みを
受けない（HW: macb の ARP が終わらない、i2c_designware / spi-dw が timeout）。USB cfg の `+0x98` と
I2S の `+0x408` = 0xffff は、何をゲートするか分からないまま標準ファームの値を写している（USB は `+0x98` = 0 でも
xhci の割り込みが届く: HW。I2S は未試験）。SDIO（標準ファームは `+0x28` = 3）は rp1-hal がリセットを解除しないので書かない。
USB の線は公開していない。

## 4. 根拠

掃引の行（I2C0/2/3・SPI1/3・ADC_FIFO・PWM1・IO_BANK1/2）は「源を止める → pending を消す → 源を立てる →
pending を確認 → 止めて消す」の対照つきで、その線の NVIC pending bit だけが立つことを見た。掃引は proc0 の
NVIC だけを見ている。この掃引だけでは、掃引した線を proc1 で受けられる
ことも、その線でハンドラに入ることも確認できない。

| 線 | 結果 | 根拠 |
|---|---|---|
| TIMER_0 / TIMER_1（26 / 27） | proc0 / proc1 のハンドラに 1000 回、1 s で 1000 回、IPSR 一致 | HW（2026-11、cold boot 2 回） |
| TIMER_2（28） | ハンドラ無し: 既定ハンドラが 1 回入り、線を無効にして記録 | HW（同上） |
| IO_BANK0（0） | proc0 は GPIO22 の force で 100 回、proc1 は Linux からの GPIO27 ドアベルで 1000 回 | HW（同上） |
| IO_BANK0（0）、`Doorbell` | proc0 の GPIO26 と proc1 の GPIO27: `raise` → ハンドラ 1 回（IPSR 16、前後の pending 0）。Linux からの SET 別名（`0x2108` / `0x2114`）で `down0` 10^4 件・`down1` 10^6 件を欠落・停止 0 で処理 | HW（2026-11-26、cold boot 1 回、lab/irq-proof、9a41f28） |
| I2C1 / SPI0（8 / 19） | `+0x108` 閉で pending 0、開でハンドラ 1 回 | HW（2026-11、cold boot 2 回） |
| SPI0 / SPI1 / SPI3（19 / 20 / 22） | DW SSI 内部ループバックで proc0 の RX / TX IRQ、データ一致、タイムアウト後の転送を確認。SPI3 の 1 MHz 復帰時間は 2 起動中 1 回で上限 3 µs 超過（17 µs） | HW（2026-11） |
| critical section | 割り込みと競合させて torn 0、最長マスク 4 µs 以下 | HW（同上） |
| I2C0 / I2C2 / I2C3（7 / 9 / 10）、SPI1 / SPI3（20 / 22） | TX FIFO 空を源に、`+0x108` 閉で 0/3、開で 3/3 | HW（2026-11、2 種のイメージで各 2 起動、同じ結果） |
| SPI2 / SPI5（21 / 24） | proc0 で公開。各線で `+0x108` 閉 0/6、開 6/6。開で対象の pending bit だけが新たに立った。全 54 パッドの一致、内部ループバック、deadline と再アームを確認。Linux の root コンソール起動後、計測区間内の SCMI 活動が 0 回の各 18,000 flush で残差は最大 3 µs（上限と同値） | HW（2026-11-28、cold boot 2 回、`lab/spi-tail`） |
| SPI2 / SPI5（21 / 24）、SCMI 負荷下の flush | 各 boot・各コントローラ・各経路 9,000 flush。残差 p99 / 最大は両方とも既定経路が 3 / 5 µs、保留時が 3 / 3 µs。両 boot・両コントローラで旧アラームの遅い位相を含む掃引を実施。保留区間内の IRQ57 入場は 0 回。トレースした SCMI 応答 4,800 件が成功 | HW（2026-11-29、cold boot 2 回、`lab/spi-tail`）。[SPI の測定条件](spi.md#hardware-proof) |
| I2C2 / I2C3（9 / 10） | オープンドレインのジャンパ配線で TX_ABRT を proc0 に配送し、AddressNack を確認 | HW（2026-11） |
| ADC_FIFO（52） | force と内部温度の実変換の両方で 3/3 | HW（同上） |
| PWM1（41） | force で 3/3 | HW（同上） |
| IO_BANK1 / IO_BANK2（1 / 2） | proc0 の INTF force で 3/3 | HW（同上）。ピンが Linux のものなので公開しない |
| UART0（25） | ログ無効の PL011 内部ループバックで proc0 の RX / RT / TX を各 100 回受信。結果は SHM で取得 | HW（2026-11、1 起動） |
| UART2〜4（43〜45） | PL011 内部ループバックで proc0 の RX / RT / TX を各 100 回受信。タイムアウト後に再受信 | HW（2026-11、各 1 起動） |
| PWM0（5）、UART1（42） | 試作ファームで番号を確認。UART1 は FT230X 対向試験、PWM0 はリロード待ちでハンドラへの配送も確認 | HW（試作ファーム、`lab/uart-parity`、[PWM](pwm.md) のリロード待ち） |
| TIMER_3（29） | rp1-hal では `TIMER.INTF` bit 3 で Linux の MSI-X vector 29 が起きるのを確認（`host_irq`、design.md §6.2）。NVIC 29 に届いたのは試作ファームでだけ | MSI-X は HW（2026-11）、NVIC は HW（試作ファーム）。rp1-hal では NVIC を再確認していない |
| Linux に残したブロック（上の表を立てた rp1-hal ファーム） | Linux 側で割り込みが届くのを見たのは I2C2 / I2C6 / SPI1 / ETH / USB。I2C0/3/4/5、SPI2..8、I2S は値が標準ファームと同じことまで | HW（2026-11、cold boot と再起動で各 1 回） |
| PIO_0 / PIO_1（50 / 51） | 個別 force で両コアの pending を観測し、proc1 の ISR に配送。各線・各 SM の RX not-empty / TX not-full とタイムアウト後の再転送を確認 | HW（2026-11-28、cold boot 2 回、idle と Linux・SCMI・ネットワーク負荷、`lab/pio-irq-parity`。この ISR 配送の観測は proc1 だけ）。公開は `pio` を宣言したコア（raw、`wait_timer` で生成、`custom_pio_handler` のどれも両コアに経路がある） |
| DMA（40） | proc0 / proc1 の個別イメージで CHEN 前に信号を有効化し、257 語の SRAM コピーと PIO TX の配送を確認。W1C で線が解除された | HW（2026-11-29、各コア cold boot 2 回、idle と Linux・SCMI・ネットワーク負荷で D-IRQ 合格。2026-12-01 に現 API で再度合格） |
| CLOCKS（59）、VBUS（60） | 未確認 | 公開しない |

SPI2 / SPI5 は最初と最後の SPI レジスタアクセスを挟む区間で全 54 パッドを比較した。
SPI に割り当て可能な 10 パッドは Linux 起動前から GPIO CTRL と PADS が一致した（HW）。
IRQ57 のバーストが thread mode の flush に重なると、ISR の実行時間が復帰時間に加わりうる。

PWM0 の配送は rp1-hal のリロード待ちでも確認した（HW、2026-11-30、[PWM](pwm.md)）。TIMER_3 の NVIC への配送は試作ファームの観測だけを
根拠に `IRQ_VERIFIED` に入れて公開している。配線は RP1 のものなのでファームが変わっても同じはず（HYP）。
regdb ではこの 2 本とも `static` のままにしてある。

掃引は lab のイメージだけが行い、ライブラリの起動経路には入っていない（STATIC）。

SCMI（57）は `Prepared::start`（`platform::prepare` の結果）が proc0 に設定する（STATIC）。宣言が proc1 を担当コアに
したときは、proc1 の IO_BANK1 線を proc1 の `main` の前に生成コードが設定し、proc0 の `start` が 57 を中継として開く。

PCIe（53）は `Prepared::start` の最後に proc0 で PERSTn の検出器として武装する（優先度 0、STATIC）。
RAM 上で動く Linux から RP1 の PCIe コントローラを unbind した試験では、IRQ53 が 1 回入り、
本体の測定値は 3 µs、共有窓の状態は Lost になった（HW、2026-11）。
`PCIE_INTE` を bit 1（PERSTn の辺）だけにし、入場で `PCIE_INTS` に何か立っていれば
窓を失ったとして `SHM_STATUS = SHM_WINDOW_LOST`、`PLAT_PCIE = Lost` を書いて線を止める。回復はしない
（RP1 の再ロード）。`PCIE_INTS` が 0 の入場が 16 回続くと検出器を止める（`DetectorOff`）。状態は
`platform::pcie_state()`（両コア）と `Pcie::lost_detail()`（proc0）で読める。
`rp1::link::enable_on_request` / `enable` は検出器が `Up` のときだけ公開し、最後の検査と `SHM_STATUS` の書き込みを
IRQ53 を含めて PRIMASK で止めた区間で行うので、公開と検出が入れ違わない（区間 B の検査の後に始まったリセットは、区間を抜けた直後に IRQ53 が書き換える。STATIC）。

**STATIC。** DMA と同じコアに wait_timer を宣言すると、既定でそのコアが IRQ40 を有効にする。
IRQ40 は全 DMA チャネルの共通線で、DMA はコア 1 つが専有する。
両コアで IRQ40 が有効になる宣言は拒否する。
デバイス IRQ と同じ優先度 4、Slot ceiling 4 を使う。チャネル信号は CHEN 前に
有効化する。ISR は terminal status を保持して W1C で線を解除し、WFE イベントと
登録済みの waker に配送する。転送側は CHEN の停止確認、terminal status、W1C の
読み戻しで退役を証明する。 [DMA IRQ40](dma.md#irq40-completion)

## 5. まだ無いもの

- I2C / SPI / UART の async API と、ISR 内で進行する転送。
- 入れ子（システム割り込み + 利用者のハンドラ）のスタック量の実測。
