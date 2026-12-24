# 安全出力

**端子が safe になることと、機器が止まることは別。** この文書の時間は「最後に正しく動いた事象から、宣言した端子が safe の語になるまで」。
EN が落ちてからモータが止まるまでの時間や惰行はドライバと機械の側の話で、ここでは扱わない。
**ピン照合が通ることと、端子が物理的に safe であることも別。** 照合が確かめるのはレジスタの語で、端子のレベルではない（§5）。

`[package.metadata.rp1.safety]` を宣言した製品だけが使う任意の機能（設計 §5）。宣言の無い像には何も入らない（0 B。全 CI 像で確認、STATIC）。
既定は RP1 の中だけで閉じる。`lease_ms` を足すと、Linux の client が feed し続ける間だけ出力を許す（§1.1）。PIO dead-man・PIO の出力（S2）はまだ無い。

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
progress_ms = 20                  # 各 progress 源はこの間隔以内に進む
enable = { gpio = 13, kind = "gpio", safe = "low" }
outputs = [{ gpio = 12, kind = "pwm", safe = "low" }]
```

コード（owner の core。PWM 出力 1 本と EN、制御周期 1 ms。trip の後に新しい arm を求めるのはこのループの方針）:

```rust
use rp1_hal::{fugit::ExtU32, pwm::{Config, DutyTicks}, safety::Phase, timer::Timer};

let pwm = p.pwm0.init(clocks).unwrap();
let mut safe = p.safety.gpio12(pwm.channel0, Config::from_ticks(5_000)).unwrap();
let mut timer = p.wait_timer;
let mut next = Timer::new().now();
loop {
    next += 1.millis();
    timer.delay_until(next).unwrap();
    match safe.service() {
        Phase::Offered => safe.arm_local(),
        Phase::Armed => { let _ = safe.drive_local(|| DutyTicks::new(2_500)); }
        _ => {}
    }
}
```

**宣言したピンは生成した `rp1::safety` だけが持つ。** owner の `ProcNPins` に EN と出力のピンは無い（`p.pins.gpio12` は無い）。
owner の `p.safety` は宣言の順に出力 1 本につき 1 回の呼び出しで `Safe` になる: PWM 出力は `gpioN(channel, config)`（宣言した block・channel の
`Channel` だけを受ける）、GPIO 出力は `gpioN()`。最初の呼び出しが宣言した全ピンを FORCE して読み戻しで確かめ、各呼び出しがその出力を IDLE から始める。
最後の呼び出しが `Safe` を返す（出力が 2 本以上なら途中は次のピンの名の段の型）。別の channel・ピンを渡すこと、出力を抜かすこと・足すこと、
宣言したピンの `Pin` を持つことはどれもコンパイルできない（`rp1-hal/tests/ui_safety`）。出力の無い宣言（EN だけ）は `p.safety.enable()`。
もう一方の core の `p.safety` は `Reporter`（`trip(code)`・`state()`・`last_trip()`）。

- `service() -> Phase`: progress の印と準備（監視が arm を提示 → owner が IDLE → settle の後の呼び出しで `PREPARED`）。`Phase` は
  `Off`・`Offered`（`arm_local()` で求める）・`Requested`・`Preparing`・`Armed`・`Blocked(Option<Reason>)`・`Exhausted`。
  監視の最初の tick の前は `Off`（監視の SysTick の 1 周期以内、prepare の前は 4S 以内）で、その後 `platform::prepare` が clk_sys を 200 MHz に
  するまでは `Blocked(None)` のまま提示が来ない（§3「prepare の前」）。`Safe` はその前に作ってよい。`Off` でも何も提示・release されず、
  `arm_local()` は何も書かず、`drive_local()` は `NotArmed` で、ピンは `Safe` を作った時の FORCE のまま（host 試験）。
- `arm_local()`: いま提示されている arm を要求する（`LOCAL_ARM`）。trip の後は 1 s 以上後の次の提示を待つ。
- `drive_local(f)`: 自分が要求した arm で出力が release されている間だけ `f()` の指令を書く。`PERMIT` を `f` の前と後で読む（d1・d4）。
  拒否は `Refused::NotArmed`・`Stale`・`Tripped(Option<Reason>)`（自分の arm が trip で終わった）。
  `Refused::ReadBack(ReadBack)` は書いた指令の store が読み戻せなかった時: この core が trip（`READ_BACK`）を報告して全ピンを FORCE 済み。
  tuple では読み戻せなかった出力の直後に trip と FORCE、その後で残りの出力にも指令を書く（端子は FORCE 済みで、IDLE は全出力に届く）。返すのは最初に読み戻せなかった store。
  tuple の出力は順に更新するので、相補駆動には外部インターロックか、両方が OFF になったことを確認できる区間が要る（STATIC、[PWM](pwm.md) 参照）。
- `trip(code)`: この core の trip 報告（PRIMASK 内で code の語と latch を同じ報告番号で → DSB → FORCE）。次の監視 tick で Blocked、記録（`last_trip()`）に code が残る。
  同じ core の割り込みの報告は code と latch の間に入らない（入れば latch と code の番号が食い違い、code が記録から落ちる）。PRIMASK の区間は load 1 回と store 2 回（約 10 命令）。
  PRIMASK は監視の読みとは順序を付けない: 監視の tick が latch を読んでから code を読むまで（数命令）に同じ core が次の報告の code を書くと、
  記録には code が残らない（`last_trip()` の `code` が `None` になる。`reason` は `Latch` のままで、拒否も `Tripped(Some(Reason::Latch))`。前の報告の code も落ちる）。FORCE と Blocked は変わらず、失うのは診断だけ（STATIC、コードの読み）。
  code の語が持つ報告番号は下位 16 bit だけなので、code の無い報告が 65,536 回続いた後の報告では、古い code が今の code に見えうる（診断だけ）。
  予約: `TripCode::DROPPED`（0xffff、`Safe` の drop）、`TripCode::READ_BACK`（0xfffe、出力の store が読み戻せなかった）。
- **drop と forget**: `Safe` を drop すると trip（`DROPPED`）。`mem::forget` すると progress が止まり、監視が progress の期限で FORCE する（§5 の行）。
- **割り込みから使う**: `static SAFE: SafeSlot<T, 1> = SafeSlot::new();` に `put` し、その core の割り込みで `SAFE.try_with(|safe| …)`。
  `Safe` は owner の core で作られ、`SafeSlot` はその core でしか出し入れできない（他の core では `put` は `Err`、`try_with` は `None` を返すが、debug assertion が有効ならどちらも panic する。STATIC）。
  thread の生存も要るなら `progress = ["isr", "thread"]` と宣言し、thread が `p.safety.thread.beat()` を打つ（`ThreadBeat`、owner の core）。
- `Safe<T>` は `T` を返さず、`&mut T` も貸さない。`Outputs` は封印（sealed）: 実装は `PwmOutput<N, C>`（指令 `DutyTicks`、IDLE = duty 0、
  周期を超える duty は周期に切り詰め）、`GpioOutput<P, SAFE_HIGH>`（指令 `PinState`、IDLE = safe のレベル）、`()`、それらの tuple（2〜4 個）だけ。宣言の出力は EN の他に 4 本まで（§2）。

feature `safety` は宣言とセットで要る（宣言の無い像の fault 経路を 1 byte も変えないため、§6）。片方だけだと、生成コードの
`rp1_rt::__safety_declared!()` / `__safety_undeclared!()` が直し方を書いたエラーで止める（未定義の名前やリンクエラーより前。宣言なしで feature だけの検査は RP1 の像のときだけ:
host の workspace の build は package の間で feature が混ざるため）。

### 1.1 `lease_ms`

Linux が計算した目標で動かす製品のための宣言。**STATIC**（host 試験と像の検査）。実機の行（`lab/lease`）は未実行で、下の時間は **HYP**。

```toml
[package.metadata.rp1.safety]
monitor = "proc0"
owner = "proc1"
progress_ms = 20
lease_ms = 100                    # 既定は無い。書かなければ今までどおり

[[package.metadata.rp1.shm]]      # 目標は普通のリングで送る。arm の番号を必ず入れる
name = "target"
kind = "ring"
core = "proc1"
direction = "linux-to-rp1"
message = "Target"                # [arm, duty]
depth = 4
```

RP1 の owner は arm を求めない。`p.safety` は `Safe<_, Leased>` を返し、`arm_local`・`drive_local` は無い。

```rust
let _ = safe.service();                                  // 今までと同じく progress_ms 以内に
while let Some([arm, duty]) = link.target.recv()? {
    let _ = safe.drive(arm, || DutyTicks::new(duty));    // 今の arm の目標だけを書く。他は Stale
}
```

Linux は `rp1_linux::Lease` で arm を求め、**目標を計算するコードから** `feed()` を呼ぶ。ライブラリは feed 用の thread を作らない:
別の thread の feed が示すのは scheduler が動いていることだけで、制御の計算が続いていることではない。

```rust
println!("{:?}", firmware.trip()?);                      // lease() より前に読む
let mut lease = firmware.lease()?;
let arm = lease.arm(Duration::from_secs(3))?;
loop {
    target.send(&[arm.number(), compute()])?;
    lease.feed()?;                                       // Lost: もう一度 arm するかはここで決める
    sleep(Duration::from_millis(10));
}
```

- 失効は RP1 だけが決める。trip の後は、Linux が新しく `arm()` を呼ぶまで出力は出ない。1 回の `arm()` は 1 つの arm だけを要求する。
- `firmware.trip()` は最後に出力を止めた arm・理由・時刻。**`firmware.lease()` より前に読む**: `lease()` は提示中の arm を取り消すので、記録が `Disarm` に置き換わる。
  そのため最初の `arm()` は約 1 s + 2S + 準備時間までかかる。`Monitor::trip()` は session も lease も要らない。
- `feed()` の間隔は `feed_budget()` より短くする（`lease_ms = 100`・`progress_ms = 20` で 93.375 ms）。thread が走れない時間も含む。
- **監視の core のコードは、`Ready` の後に `rp1_link::flush_window` を呼ばない。** リンクが落ちた時に進行中のアクセスを持つ core は止まりうる（UNKNOWN）。
  監視の core に `shm` の端点が無いことは build が調べる（§2）。`flush_window` は調べない。
- **EN のピン**は `safe = "low"` とし、reset 時の pull が下向きで、ドライバの入力をその pull で保てるものを選ぶ。保てなければ外付けの抵抗を足す。
  reboot・poweroff では RP1 の reset が失効より先に来うる。その間のレベルを決めるのは pull か抵抗だけ。
- PWM は端子の override の後ろで回り続ける。モータが止まるまでの時間はこの文書の外。

## 2. 宣言の規則（E7）

| 規則 | 理由 |
|---|---|
| `monitor`・`owner` は `"proc0"` / `"proc1"`。同じ core も可（警告。§5 の「片コア停止」の行は名乗れない） | 設計 §10 |
| `progress_ms` は 4〜335。監視周期 S = progress_ms / 4 | SysTick は 200 MHz で 24 bit（S ≤ 83,886 µs）、S ≥ 1 ms |
| `progress`（任意、既定 `["loop"]`）: `service()` の文脈 `"loop"` か `"isr"` を 1 つ、加えて `"thread"` | 各源が P 以内に進まなければ Blocked |
| `prepare_ms`（任意、既定 3 × progress_ms） | 下の「準備時間」 |
| 出力は EN の他に 4 本まで | `Outputs` の tuple は 4 個まで（設計の tuple の上限）。出力ごとに監視の毎 tick のピン照合と FORCE が長くなる |
| `enable.kind = "gpio"`、出力の `kind` は `"gpio"` か `"pwm"` | EN は RIO で出す。`"pio"` は拒否（PIO の出力は PIO dead-man と一緒に S2） |
| 各ピンは owner の所有（`gpio` / `pwmN` の channel）、重複なし | 表の FUNCSEL を宣言から作る |
| PWM 出力の channel を運べる別のピンを、どちらの core も持たない | その channel を別のピンに出してから `p.safety` に渡すと、gate が FORCE しないピンを駆動できる |
| `gpio_irq` のピンは不可 | FORCE / RELEASE は CTRL を語全体で書くので、CTRL の IRQ mask を消す |
| どちらの core も `systick = true` 不可 | 両 core の SysTick を監視と backstop が使う |
| `lease_ms`（任意）は `progress_ms`〜10,000。その時 `progress_ms` は 7 以上 | 監視が次に読むまでの feed の番号の一周と、feed の余裕（docs/protocol.md §10） |
| `lease_ms` があれば `monitor` ≠ `owner`、監視の core に `shm` の端点が無い、`shm` が 1 つ以上ある | リンク断で監視が止まらないため。Linux は session の中で feed する |
| `clock.clk_sys_hz` は 200 MHz（v0.1 が受け付ける唯一の値） | 両 SysTick の reload は 200 MHz の S。監視は clk_sys がこの時計でない間 arm を出さない（§3） |
| `services.scmi` の `core = "proc1"` と一緒に宣言できない（この版） | gate と同居を調べた SCMI サーバーは proc0 の IRQ57 だけ（host 試験、静的検査、ISRAM の収まり、実機の `lab/safe-outputs` の boot、§7）。proc1 のサーバーと IRQ57 の中継は gate と一緒に試験した像が無い |

**pad は宣言から作る**（`drive = "2mA" | "4mA" | "8mA" | "12mA"`、`slew = "slow" | "fast"`、`pull = "none" | "down" | "up" | "keep"`）。
既定: `gpio` は 4 mA・slow・pull-down（`PadConfig::OUTPUT_DEFAULT`）、`pwm` は 8 mA・fast・pull なし（PWM driver の値）。どちらも IE と Schmitt は有効。
pad を書くのは FORCE だけ（OD = 0）で、driver はこのピンの pad に触れない（ピンを持たない）。だから FORCE が製品の pad を変えることは無い。

**準備時間**（設計 §3.4 からの逸脱、記録）: owner は arm の準備に 2P + settle + S + M（M = `MONITOR_DELAY_BUDGET_US` = 1 ms、H）かかる。
設計の `prepare_ms = max(P, 4S)`（lease なし）はこれを収めず、どの arm も準備を終えられないので、既定を 3P にした。
検査は 2 段: **build** が 2P + S + M ≤ `prepare_ms` を調べ（E7）、**`p.safety.gpioN`** が FORCE の後に出力の settle（PWM は `config` で決まる 2 周期）が残り
`prepare_ms − (2P + S + M)` に入るかを調べる。入らなければ `SetupError::PrepareTooShort { needed_ms }`（EN は FORCE 済み、channel は始めない）。

## 3. 動き

```
FORCE   = ピンごとに CTRL 全体 (FUNCSEL | OUTOVER 2/3 | OEOVER 3) → その CTRL の readback、PAD 全体 (OD=0) → その PAD の readback。EN が先
RELEASE = ピンごとに CTRL = FUNCSEL だけ → その CTRL の readback。EN が最後
```

コードは `rp1_proto::safety::gate` と `lease::Watcher`（host の模型が調べたもの、docs/protocol.md §10・§11）をそのまま動かす。HAL が足すのはハードウェアの側
（語の置き場所、MMIO、PRIMASK、時計、表、ピン照合）だけで、すべて `safety/io.rs` の 1 つの `gate::Io` 実装（`Hw`）を通る。

- **作る順**（`p.safety`）: IO_BANK0 の reset 解除を読み戻して DONE を待つ → FORCE（各 store を readback）→ 全ピンの CTRL・PAD が SAFE の語か確かめる
  （違えば `SetupError::PinAudit`、ここで止まる）→ EN の RIO OUT（active）→ 読み戻し → RIO OE → 読み戻し → 出力ごとに IDLE（PWM: DUTY 0 → 読み戻し、RANGE・PHASE・CTRL → 読み戻し、
  channel の enable → 読み戻し、UPDATE → GLOBAL_CTRL の readback。GPIO: RIO OUT = safe → 読み戻し、OE → 読み戻し）。EN が RIO を出すのは release の後だけ。
- **監視**（monitor core の SysTick、優先度 2、周期 S）: `MON_BEAT += 1` → Armed 以外は FORCE → latch・両 core の `STATE`・健康を見て
  Blocked / Idle（提示、1 s に 1 回まで）/ Preparing / release（m2〜m4 を PRIMASK 内）/ Armed。
- **prepare の前**（STATIC）: 両 core の SysTick は生成した resources が `main` の前に始める（宣言したピンをどの経路より先に FORCE するため）。
  reload は clk_sys = 200 MHz の S だが、clk_sys は `platform::prepare` の step 2 までは XOSC（50 MHz）なので、その間の周期は **4S**
  （backstop も同じ。proc1 を prepare の前に起動した場合）。監視はこの間も毎 tick FORCE する。arm は出さない: 健康の最初の項目が
  clk_sys のレジスタ（CTRL・DIV・SEL と PLL_SYS）を毎 tick 読み、PLL_SYS 200 MHz でなければ健康でない。だから提示も release も、
  2 つの SysTick の周期が S になった後の tick だけ（owner が `LOCAL_ARM` を書いても、`Safe` を早く作っても、prepare が切り替えの前に
  失敗しても同じ）。arm の途中で clk_sys が変われば Blocked、理由 `Clock`。この間の backstop の停止検出は TIMER の 4S なので、
  監視の 4S の拍と重なって 1 回報告することがある（安全側、latch が 1 進むだけ）。
- **健康**: clk_sys（上）、progress と**ピン照合**。progress は各源の印（`service()` ごと、`ThreadBeat::beat()` ごとに +1）を先に読み、次に時刻を読む。
  監視は印が変わったのを見た時刻を 64 bit で持ち、その時刻から P を過ぎたら健康でない（2 つの読みの間の印は次の tick で数える。時刻の繰り上がり・長い停止の後も同じ）。
  ピン照合は表の全ピンの CTRL と PAD を読み、tick の開始が Armed なら RUN の語、それ以外は SAFE の語と比べる。違えば Blocked、理由 `PinAudit`、記録に最初の不一致のピンとレジスタ。
  ただし tick が読んだ core の `STATE` が Running でなければ（その tick で arm は必ず終わる）、終わった core の FORCE が途中かもしれないので、Armed の tick でもピンの CTRL が SAFE の語なら不一致としない
  （CTRL は RUN の語も SAFE の語も通す。PAD は前と同じく 1 つの語だけ）。そうして不一致が無ければ記録は `Conditions` で、どの core がどう終わったかはその core の status 語（`STATE` と詳細）にある。HW 2026-12-10: `lab/servo-observe` の end-stop 像 1 boot で、owner の `stop` の後の記録が `Conditions`（ピンなし）、同じ像と trips 像の別の主体の CTRL 書き込み 各 20 回は `PinAudit`（GPIO12）のまま。`lab/safe-outputs` のゲート（診断 2 boot・本番 6 boot）も PASS。
  RUN の語・SAFE の語のどちらでもない CTRL、違う PAD は別の主体の書き込みとして、照合まで進んだ tick ではどのピンでも `PinAudit`（その最初の不一致のピンとレジスタ。前なら先に SAFE の CTRL で止まっていた所を越えて見る）。
  RUN か SAFE の語そのものを書いた別の主体は、終わりの FORCE と区別できない（どちらの語も gate が書く語）。
  **記録の順**（コードの順。この順は前から同じ）: その tick の latch の標本が承認と違えば `Latch`（drop の `DROPPED` を含む）。そうでなければ健康の順に、clk_sys が違えば `Clock`（ピンは読まない）、
  progress が止まっていれば `Conditions`（照合しない）、最初のピンの不一致があれば `PinAudit`、どれも無く core の終わりを読んでいれば `Conditions`。だから「別の主体の書き込みは `PinAudit`」は照合まで進んだ tick だけ:
  例えば止まった owner・clk_sys の違い・別の主体の CTRL が重なれば `Clock`、progress の期限切れが重なれば `Conditions`。release が m4 の読み直しで中止した時は、原因が `STATE` でも記録は `Latch`。
  **時機**: どの tick で Blocked になり、どのピンを FORCE するかは前と同じ（`running` が偽の tick は前と同じく Blocked）。ただし同じ tick の中で、監視の FORCE の前の仕事が増えうる:
  終わりを読んだ Armed の tick で owner の FORCE が途中（EN の CTRL は SAFE、他は RUN）なら、前は EN の CTRL で照合を抜けたが、今は EN の PAD と残りのピンの CTRL・PAD を読んでから
  監視の `PREP = 0`・`PERMIT = 0`・FORCE・Blocked に進む。増えるのは最大 2N − 1 回の volatile な読み（N は EN を含むピン数。5 本なら 9 回）で、その時間は測っていない（APB の読みの時間は実機で未測定）。
  その読みの 1 つが止まれば、前なら block に入っていた所で監視が止まる（`PERMIT` を消す前）。終わる core 自身の `STATE` → DSB → FORCE は変わらない。
  **残る 1 tick の競合**: tick は `STATE(0)`・`STATE(1)` の順に 1 回だけ読み、その組で照合と `running` を決める。終わる core の `STATE` の読みが Running を返した直後に、その core が終わりを公開して
  ある CTRL を FORCE し、監視がその CTRL を後で読めば、その tick は RUN を期待したまま `PinAudit` を記録する（上位の結果が無く照合まで進んだ時）。窓はその core の `STATE` の読みの直後から
  その CTRL の読みまで（clk_sys・progress の読みと前のピンの読みを含む）。Blocked の tick は記録を書き直さないので、まれに、きれいな停止の記録が `PinAudit` になりうる（1 tick だけの窓。時間の上限は求めていない）。
  照合は「Armed なのに端子は FORCE 済み」（遅れて着いた FORCE）から出る唯一の経路なので必須。
- **backstop**（もう一方の core の SysTick、周期 S）: 自分の未承認の報告がある間は毎回 FORCE。`MON_BEAT` が 4S 動かなければ 1 回だけ trip を報告して（code なし）、動くまで毎回 FORCE。
  開始時の `MON_BEAT` は 0 なので、監視が backstop より 4S 以上遅れて始まると起動時に 1 回報告する（無害、latch が 1 進むだけ）。
- **core の終わり**（`status::stop`・panic・fault）: 詳細 → `STATE` → DSB → FORCE（`gate::end`）。feature `safety` の rp1-rt が終わりの記録（`record`。`stop`・fault は
  `finish` から、panic は `record_panic` から）の中で生成した hook を呼ぶ。
  その前に `stop`・fault（`finish`）と既定の panic handler は、最初の終わりかどうかの判定と FORCE より先に、ログの hook（`__rp1_log_end`、`[log]` が無ければ空）を毎回呼ぶ
  （独自の panic handler では、`record_panic` の後の `status::park` か `stop` が呼ぶので、FORCE の後になる）。中身は有界で、
  呼び出し、自 core の IN_LOG の load と分岐、切ったメッセージがあれば DMB と共有 SRAM の 1 語の store（UART に触れず、待たず、再試行しない）。
  この前置きの間 `STATE` は Running のままで、もう一方の core の書き手がログに入りうる（STATIC）。新しい rp1-rt には、同じ版の rp1-build で生成し直した
  binding が要る（古い生成コードでは `__rp1_log_end` が未定義で link に失敗する）。
- **SCMI**（この版では proc0 の IRQ57 がサーバー。monitor でも owner でもよい）: SCMI の線は優先度 6 / 7、監視と backstop の SysTick は 2 なので、
  SCMI は gate を遅らせない。gate のどの経路も SCMI に依らない。
- **SCMI を処理する core の終わり**（STATIC、コードから。HW 2026-12-04: `lab/safe-outputs` の end-monitor 像 2 つ、各 1 boot。終わった後の SCMI の読み 20 回がすべて応答）: 終わりの記録が他の core と同じく FORCE する。
  **SCMI が続く条件**: 既定の panic handler と fault の park は BASEPRI を優先度 2 まで上げ、IRQ57 が動いていなければ fault の優先度に上げて処理を続ける
  （rp1-rt の `mask_for_park`）。その core の SysTick は止まり、もう一方の core が FORCE を保つ（backstop なら `MON_BEAT` が止まって毎回 FORCE、
  監視なら相手の `STATE` を見て Blocked）。`status::stop`・`status::park` は何も mask しないので、SCMI もその core の SysTick も（その文脈より優先度が高ければ）動き続ける。
  独自の panic handler の終わり（`record_panic` の後の `park` か `stop`）も mask しない。
  IRQ57 の処理中に終わった時のほか、IRQ57 を mask したまま、または IRQ57 と同じか高い優先度の ISR 内で `status::stop`・`status::park` に入った時も SCMI は止まる（Linux の要求は 30 ms ごとにタイムアウト）。これを許すのは、SCMI が書けるものが FORCE した端子に届かないから: FORCE は IO_BANK0 の
  override（OUTOVER・OEOVER）でどの時計にも依らない。clk_sys などの固定の時計と、像が宣言した block（PWM 出力の PWM）の時計は SCMI では
  変わらない（rate の変更は `DENIED`、enable は票だけ、`rp1_hal::scmi`）。SCMI が書くのは Linux の block の時計の生成器だけ。止めると Linux の
  時計の操作が再起動まで 1 件ずつ止まり、安全側に得るものは無い。
- **語**: `LATCH[2]`・`ACKED[2]`・`PERMIT`・`PREP`・`MON_BEAT`・`PREPARED`・`LOCAL_ARM`・2 つの progress・`SAFE_STATE`・`TRIP_*`・trip の pin と code は共有 SRAM の 1 つの static
  （`.shared`、resident）で、すべて atomic の素の load / store（RMW なし）。core の `STATE` は rp1-rt の status と同じ atomic の語（`rp1_rt::status::__state_word`）。
  compiler fence で MMIO（volatile）との順を保ち、DSB は模型のある場所だけ。RP1 の中だけの語で、wire には載らない（Linux から読めるのは `lease_ms` を宣言した時の写しだけ、§1.1）。
- **出力の store**: DUTY・RIO OUT は書いた後に同じレジスタを読んで比べる。違えば trip（`READ_BACK`）。settle はその readback の後から数える:
  PWM は「DUTY は次の周期境界で効く」（datasheet、DOC）に 2 周期を見込む（実機は **H**）、GPIO は 0（RIO OUT から pad までクロックなし、**H**）。
  時刻を 1 µs 単位で読むため、PWM の settle 判定は実際の 2 周期より最大 1 µs 早く成立しうる（STATIC）。

## 4. 常駐部（C-1）

監視と backstop の handler は `#[rp1_rt::resident(isram)]`、表と出力の行は名前つきの `#[rp1_rt::resident(shared)]` static（`TABLE`、`OUTPUTS`）、
語は `#[resident(shared)]`、各 core の状態は `#[resident]`（DSRAM）。gate・Watcher の関数は `#[inline(always)]` で handler に入る。
`cargo rp1 check` と `cargo rp1 build`（最後の link の後）が、NOTE の SAFETY レコードが安全出力を宣言する像すべてで次の規則を調べ、破れば関数と番地を挙げて失敗する。
次の表に書いた範囲を強制する（STATIC）。根は 2 つの handler と、単独の関数として残った core 終了の hook（`__rp1_safety_end`）。

| 規則 | 内容 |
|---|---|
| 1. 根 | 2 つの SysTick ベクタが入れるのは監視と backstop の handler で、全体が常駐 ISRAM にあり、命令がある |
| 2. 関数 | 根から直接の分岐（番地で辿る。thunk は本体を確かめる）で届く関数の全体が常駐部にある。分岐は関数の先頭に入る。行き先が読めない分岐、大きさのある関数に属さない行き先、範囲の違う別の関数の symbol と重なる関数は失敗 |
| 3. 制御の流れ | 届く関数に間接分岐（`bx lr` 以外の、レジスタや計算で決まる分岐）が無い。入った時の lr で戻り、末尾呼び出しする: lr と sp に触れないか、先頭で最初に lr を保存し、どの出口の直前でもその frame 全体を戻す。sp を通した store は自分の frame の中で、保存した lr より下にある（frame の外は呼び出し元の stack なので、stack で渡された引数へ書く関数も拒否する）。分岐の行き先は命令で、データや関数の外へ流れ落ちない。例外に入る `svc`・`bkpt`・`udf` と、MSP・PSP・CONTROL への `msr` は無い。検査の知らない命令と、読めない・同じ番地が重なる逆アセンブルの行は拒否する |
| 4. 分岐表 | `tbb` / `tbh` の表の行き先がすべて同じ関数の命令。`tbb` の表の後の詰めの 0 は行き先と見分けられないので、奇数個の `tbb` の表は拒否する |
| 5. データ | 届く関数が作る番地のうち、像の section・core の memory（ISRAM・DSRAM）・共有 SRAM の像の部分を指すもの（どの section にも属さない所を含む）は、常駐のコード、常駐の static（gate の語、監視と backstop の状態、`TABLE`、`OUTPUTS`、`lab/safe-outputs` の計数）、link page のどれか。番地とは、`mov` の即値、関数の中の literal の語、`movt` とそこへの途中に分岐も合流も無い `movw` の組。その番地を持つレジスタが次に書かれるまでの間に、load / store が定数のずれ（`[rN, #n]`、`ldm` / `stm`）で触る byte も同じ範囲に限る。像を指す `movt` にその `movw` が無ければ拒否する。pc は関数の中の literal を読むためにだけ使う |
| 6. 表 | `TABLE` と `OUTPUTS` は同じ module の 1 つずつの名前つきの static で、全体が `.shared` にある。表の語のうち像を指すものは行を指し、1 つ以上が行を指す |

規則 3〜5 は compiler が gate に出す形だけを認め、それ以外は正しいコードでも拒否する（例: 分岐の後で frame を作る関数）。値の解析はしない。
保証しないもの（前提）:

- 分岐表の添字は表の中にある（compiler の配置を信じる）。
- 番地の足し算・別のレジスタへの写し・添字のレジスタなど上に無い計算の結果、メモリから読んだポインタ、sp 以外のレジスタを通した stack への store は追わない。
- レジスタに入れて呼び出し先へ渡した番地は、呼び出し先の中では追わない（呼び出した関数で作った番地そのものは調べる）。書き戻し（`[rN, #n]!`、`[rN], #n`、`ldm rN!`）の後のレジスタも追わない。
- symbol の範囲と、命令とデータの境目の印（`$t` / `$d`）は正しいとみなす。lr と sp 以外の callee-saved レジスタを戻すことは調べない。
- 割り込みの禁止と待機の命令は調べない。`cpsid`・PRIMASK などへの `msr` の後で割り込みを許可し直すことも、`wfi`・`wfe` が無いことも確かめない（gate 自身が短い区間で `cpsid` / `cpsie` を使う）。禁止したまま戻る handler は、その core の以後の tick を止める。
- 常駐の static は symbol の名前と section（`.shared` / `.bss`）で見分ける。`#[rp1_rt::resident]` が付いていたかは ELF に残らない。

いま常駐部の外にある関数も ISRAM などから正しく実行されるが、常駐部の外にあることは再読み込みの設計（C-1）の前提を破る。
**既知の限界**: 規則が辿らないものが 2 つある。アプリの `Safe::service` の経路（owner のスレッドか IRQ）と、hook が inline された終了の処理（`finish`、panic、fault）。いまの release の像では hook はすべて inline され、終了の処理の配置は調べていない。
`cargo rp1 check` が通っても、`__rp1_safety_end` が inline された終了の経路が常駐部にあることは示さない（STATIC）。
`lab/safe-outputs/static_check.py`（CI の lab と example の行だけ）は同じ規則の別の実装で、lab の計測の配置も調べる。ただし規則 1 のベクタの語は読まず、handler を名前で見つける。2 つの一致は、保存した 3 つの像と両方の試験の例で確かめたもので、すべての入力での一致ではない。
opt-level は方針として release の `"s"` だけを扱い、`"z"` は扱わない。根拠（STATIC、lab/safe-outputs を `"z"` で作った像）: gate の補助関数（`audit` の closure、`CoreState::word`）が
inline されず常駐部の外に出て `cargo rp1 check` が拒否し、`__rp1_safety_end` は `.rodata` の表を読む（規則 5 に反する）。
fault 経路の hook は rp1-rt の `finish`（常駐部の外）に inline される。

## 5. 保証表

記号: P = progress_ms、S = P/4、M = 監視 SysTick の最大入場遅延、M' = backstop の同じ値、W = FORCE の表の時間（store と readback × 2 × ピン）、W_r = release の m2〜m4。
M・M'・W・W_r は **UNKNOWN**（`lab/safe-outputs` の測定 2 で測る。実機の値は boot ごとに測ってその boot の行の上限に使う。counted は像ごとに 1 boot だけなので、製品の上限としての数値は名乗らない）。
観測値（HW、2026-12-24、counted の 6 boot の最大、fault を起こす窓を除く）: M 0 µs、M' 1 µs（どちらも 1 µs 刻み）、W 2.25 µs、W_r 3.67 µs。最大の観測であって上限ではない。

根拠の印: **model** = host の模型（`rp1_proto::safety::tests`、全 interleaving、STATIC）、**host** = HAL の host 試験（`rp1_hal::safety::tests`、記録した MMIO、STATIC）、
**H** = 前提 H の下でだけ成り立つ（下）、**HW** = 実機で測った（下の表の行はまだ HW に上げていない: counted は像ごとに 1 boot、§7）、**UNKNOWN** = 値が無い。

**模型が扱うもの・扱わないもの**: 模型（M2a / M2b）は gate と Watcher の手順を語と 2 つのピン（EN・X）の単位で、全 interleaving と core の停止で調べる。
扱わないもの: 時刻の値（G1〜G3 は時計なし、G4 は S/4 単位）、RT の詳細記録・例外入場・割り込み待ち、端子への到達（レジスタの語まで）、HAL の配線（host 試験が見る）、
出力の store の readback、Linux。d4 の後の trip では許可済みの指令が比較レジスタにだけ入りうる（端子は FORCE 済み、次の arm は IDLE と settle を経る）。
`arm_local` は見た提示の番号を書くので、古い番号は別の提示を解放しない。backstop は別の core の SysTick と自分の状態で `MON_BEAT` と自分の `LATCH`・`ACKED` を読み、
監視の thread の再開を要らない。どれも TIMER・共有 SRAM・APB が動くことに依る。

上限の起点: 「trip」の行は報告の FORCE の始まりから（その前の PRIMASK 内の code・latch の store と DSB、割り込み待ちは含まない）。「core の終わり」の行は終わりの経路に入った時から:
`stop`・fault は `finish` に入った時から（ログの hook、詳細の store と barrier、STATE の store と DSB、FORCE）。既定の panic handler は handler に入った時から（入口で PRIMASK、ログの hook、
`record_panic` の詳細の store と barrier、STATE の store と DSB、FORCE、その後に park の mask（BASEPRI）を置いて PRIMASK を解く）。独自の panic handler は `record_panic` に入った時から（詳細の store と barrier、STATE の store と DSB、
FORCE。ログの hook は FORCE の後、終わりの `park` か `stop` で走る）。panic が handler に入るまでの時間と、独自の handler が `record_panic` の前に走らせるコードは含まない。
記録の経路に入れず `STATE` が Running のままなら、効くのは progress か `MON_BEAT` の期限の行。
終端の `STATE` の store から FORCE までにさらに HardFault か NMI が入って FORCE が実行されなければ、上限を与えるのはもう一方の core だけ（owner が終われば監視の次の tick、監視が終われば backstop の `MON_BEAT` の行。STATIC）。

| 状況 | 検出 | 上限 | 根拠 | 前提・限界 |
|---|---|---|---|---|
| owner の無限ループ・PRIMASK 固定・lockup、`Safe` の forget | progress | **P + 2S + 2M + W**（最後の印から。監視が印の変化を見るまで S + M、期限後の tick まで S + M） | model（B6、G4）+ host（`an_owner_without_progress_loses_the_arm`、`a_dropped_safe_trips_and_a_forgotten_one_loses_its_arm_at_the_deadline`、`a_beat_between_the_reads_keeps_an_armed_owner_armed`）、H、M・W は UNKNOWN | APB が生きていること。lockup で RP1 が reset するかは UNKNOWN |
| thread の停止（`progress = [.., "thread"]`） | progress | 同上 | host（`a_declared_thread_beat_is_a_progress_source`） | 同上 |
| owner の panic・fault・`stop` | 終わりの記録の FORCE（`stop`・fault は `finish`、panic は `record_panic`）。記録は次の tick が上の順で決める（end だけなら `Conditions`、終わった core と状態はその status 語。まれに上の 1 tick の競合で `PinAudit`） | **ログの hook（`stop`・fault・既定の panic handler だけ。独自の panic handler では FORCE の後）+ 詳細の store と barrier + STATE の store と DSB + W**（上の起点から。release と競合しても、その間の EN は W_r の窓の中） | model（B9）+ host（`a_core_end_stores_its_state_in_the_status_word_and_forces`）、H、値は UNKNOWN | fault 文脈は何も待たない。panic の handler 入場と独自の handler のコードは上限に含まない。記録の経路に入れなければ progress の行 |
| 監視 core の panic・fault・`stop` | 終わりの記録の FORCE。監視の SysTick より優先度の低い文脈で割り込みを mask せずに終わった時（thread mode の `stop`、thread mode の panic で独自の handler が `record_panic` の後に `park` か `stop` で終わった時）は監視の SysTick が動き続けるので、次の tick が上の順で記録する（end なら `Conditions`、監視の core（宣言で proc0 か proc1）の status 語）。SysTick と同じか高い優先度の ISR の中の終わり、mask したままの `stop`、既定の panic handler（入口から PRIMASK で mask し、記録の後に park の BASEPRI に替える）、fault は SysTick が動かないので監視の新しい記録は無い（公開された状態は Armed のままのことがある）。どれも記録の FORCE は走り、SysTick が止まった時は backstop が `MON_BEAT` の停止から 4S 後に 1 回報告して以後毎回 FORCE | 同上 | 同上 | 入れなければ `MON_BEAT` の行。独自の panic handler が mask するかどうかはそのコード次第 |
| `Safe` の drop | trip（`DROPPED`） | **W**（drop から） | host（`a_dropped_safe_trips_and_…`） | — |
| 監視 core の停止（trip なし） | `MON_BEAT` | **4S + 2S + 2M' + W** | model（B6、G4）+ host（backstop の試験）、H | owner 側の SysTick が動くこと |
| 監視 core の停止、未承認の trip あり（release 直後を含む） | backstop | **S + M' + W** | model（B1）、H | 報告した core が生きていること |
| trip と release の同時（EN が FORCE の後に一瞬上がる） | m4 | 正常時 **W_r + W**（trip から。release の窓と、窓の中の m4 の FORCE）。監視 core が m2〜m4 で停止なら S + M' + W | model（B2・B5）、H | その間の duty は IDLE。EN だけを見る機器には µs のパルスが見えうる |
| trip（`trip(code)`、`Reporter::trip(code)`） | 報告した文脈の FORCE | **W**（FORCE の始まりから）。arm は次の tick で Blocked、記録に code（同じ core の割り込みが報告に重なっても、記録の code は最後の報告のもの。監視の読みに次の報告が重なると code は残らない、上の `trip(code)` の項） | model（B1・B7）+ host（`a_trip_forces_and_the_next_tick_blocks_with_its_code`、`a_report_from_an_interrupt_inside_a_report_keeps_code_and_latch_together`）、H | — |
| 出力の store が読み戻せない（DUTY・RIO OUT） | readback | **W**（readback から。tuple の残りの出力の store は FORCE の後）+ 次の tick で Blocked。`drive_local` は `Refused::ReadBack` | host（`an_output_store_that_does_not_read_back_trips`、`a_store_that_does_not_read_back_forces_before_the_later_outputs_and_is_returned`） | 模型の外。`service()` の IDLE で起きた時は trip だけ（arm は Blocked になり、`Phase` で見える） |
| 古い指令が release で出る | p1 / p3 | 出ない（release の前に IDLE が settle 済み） | model（B4）、settle = 2 PWM 周期は **H** | settle の値は S1b で測る |
| 別の arm の指令 | d2・d4 | 書かない | model（B3・B3b）+ host | — |
| 1 回の誤書き込み（IO_BANK0 / PADS、表のピン） | ピン照合 | **S + M + W**。その間は誤った出力が出る | host（`the_pin_audit_*`）。H に依らない | 表のピンだけ。照合が通るのはレジスタの語で、端子のレベルではない（壊れた PAD が FORCE を受け付けなければ、Blocked は端子のレベルを決めない） |
| 「Armed なのに端子は FORCE 済み」（遅れて着いた FORCE） | ピン照合 | 次の tick（S + M）で Blocked（`PinAudit`） | 模型の記録 trace + host、H に依らない | 安全側（端子は safe）の食い違い |
| 別の主体が出力レジスタを書き続ける | ピン照合 | **上限なし**（毎 tick FORCE しても、また書かれる） | — | 非 Armed の tick は照合の前に FORCE するので、直前の誤書き込みを直して照合が通ることもある |
| Linux の client の終了（SIGKILL・abort・Ctrl-C）・停止・飢餓、kernel panic。`lease_ms` あり | 監視（lease の失効） | **L + 2S + 2M + W**（最後の store が着いてから。M はここでは `LEASE` の読みと FORCE の最初の store の遅い方まで）。記録は、arm を持っていれば `Expired`、終わる前に `Lease` が drop されれば `Disarm`（次の行）、準備中なら owner の準備の期限が先に来て `PrepareTimeout` のこともある。時間の上限はどれも同じ。arm を要求する前（Idle）に終われば記録は残らない | model（A4、A5、A7）+ host（`leased` の試験、`the_time_to_safe_holds_with_every_tick_jittered`）。HYP: 実機の行は未実行 | Linux の遅れに上限は無く、生きた client も arm を失いうる。kernel panic の後の自動 reset が先に来れば次の行 |
| `Lease` の drop・`disarm()`。`lease_ms` あり | 監視 | **S + M + W**（取消しが着いてから）。記録は `Disarm` | model + host。HYP | drop しても session が既に無ければ何も書かない（上の行） |
| PCIe の reset で窓を失った（PERSTn の割り込みが `SHM_WINDOW_LOST` を書いた）。`lease_ms` あり | 監視（リンク） | **S + M + W**（語が書かれてから）。記録は `Conditions` | host（`an_arm_ends_at_the_tick_after_the_window_was_lost`、`a_request_from_before_the_window_was_lost_releases_nothing`）。HYP | 以後 RP1 を再ロードするまで arm を提示しない。`lease_ms` なしでは見ない |
| Linux の reboot・poweroff。`lease_ms` あり | 監視、または RP1 の reset | 上の 2 行。RP1 の reset が先なら pull か外付け抵抗 | HYP | 記録は失われうる |
| Linux の停止。`lease_ms` なし | なし | 対象外 | — | — |
| 表の外のピン | なし | 対象外 | — | — |
| 優先度 0 / 1 か PRIMASK の暴走で両 core の SysTick が飢餓、APB / PCIe の bus stall、両 core 停止 | なし | **上限なし** | model（B8: 2 core 停止は反例が出る） | dead-man（S2）か外部 watchdog |
| 電源投入 → 監視の最初の tick、RP1 reset 中 | なし | pad は reset 時 OD = 1（DS 表 21、DOC）。レベルは pull / 外付け抵抗次第 | DOC | 最初の tick 以後は FORCE |
| `p.safety` の前 | 監視の FORCE | 監視の開始から **4S + M** 以内の最初の tick から FORCE（clk_sys が XOSC の間の周期は 4S）。driver はピンを持たないので、`p.safety` が FORCE するまでピンを駆動できない | STATIC | — |
| `platform::prepare` の前（clk_sys = XOSC） | 健康（clk_sys のレジスタ） | arm を出さない・release しない（周期 4S の間、§3「prepare の前」）。arm の途中で clk_sys が変われば次の tick で Blocked（`Clock`。clk_sys が XOSC に戻った時、その tick は最大 4S + M 後） | host（`no_arm_is_offered_or_released_before_clk_sys_is_final`、`an_arm_ends_when_clk_sys_leaves_its_final_clock`）。実機の行（`lab/safe-outputs` の `SAFE_CLOCK`、`lab/safe-outputs-early`）は HW 2026-12-04（§7） | この間の上限は 4S を使う（progress の行は P + 8S + 2M + W） |
| clk_sys / PLL / XOSC 停止 | なし | 上限なし | — | 最後の出力が続く見込み（I） |
| 誤った duty・目標 | なし | 防げない | — | 利用者の上限検査 |
| 監視と owner が同じ core | — | 「片コア停止」の行（owner と監視の停止）は名乗れない | — | build が警告 |

**前提 H**（`docs/protocol.md` §11）: APB の readback でその core の store が完了する、2 core の APB store は readback の順に見える。
m4（B5）・fault と release（B9）・release の窓（B2）・FORCE の readback の意味（B7）は行全体がこの下。B1・B6 は「報告が着く → FORCE が着く」と「readback の時点で FORCE が着いている」の部分がこの下。
B3・B3b・B4 は共有 SRAM の語だけで、「SRAM の store は DSB で完了する」（DOC + HYP）の下。実機の S1P 探針は反例 0 だが位相の被覆が不完全で、H は HW に上がっていない。
そのため安全出力の APB の store は DSB だけに頼らず、どれも同じレジスタの readback が続く（FORCE・RELEASE は各 CTRL・PAD、作る順の RESETS・RIO・PWM、出力の DUTY・UPDATE・RIO OUT。
自分で消える UPDATE だけは値を比べず、readback が完了させるだけ）。PADS は IO_BANK0 と別の slave で、その store を完了させるのは PADS 自身の readback。
ピン照合と backstop を必ず含む。

## 6. 0 B（宣言の無い像）

- 生成コードは宣言がある時だけ出る（`rp1::safety`、両 core の `safety` field、SysTick handler、hook）。宣言の無い像には `rp1_rt::__safety_undeclared!()` の 1 行だけ（何にも展開しない）。
  宣言の hash は `safety` が無ければ変わらない。
- rp1-rt の終わりの記録（`record`）の hook は feature `safety`（rp1-hal の `safety` が有効にする）の時だけ。feature は像ごとの cargo の build で決まる。
- `rp1_hal::safety` は feature `safety` の時だけある。
- 確認: base（origin/main）と全 CI firmware 像の handler 同一性（`lab/handler-identity.py --allow-location-lines`）と大きさ（STATIC、実行メモに記録）。

## 7. 試験

| 試験 | 壊すと落ちるもの |
|---|---|
| rp1-proto `safety::tests`（M2a / M2b の模型、変異つき） | gate と Watcher の規則（docs/protocol.md §10・§11）。HAL は FORCE と RELEASE の各 store に readback を足した（模型は各 CTRL の readback を 1 step にする） |
| rp1-hal `safety::tests`（`an_arm_is_offered_prepared_released_and_driven` ほか） | HAL の配線: 作る順と readback、語の対応、IDLE → settle → PREPARED、RUN の順、trip と code（同じ core の割り込みの報告が重なる場合を含む）、読み戻せない指令の戻り値、progress（2 つの読みの間の印、繰り上がり、thread）、ピン照合の記録、backstop、drop / forget、`SafeSlot`、`PrepareTooShort` |
| rp1-hal `tests/ui_safety`・`tests/pass_safety`（rp1-build が生成したコード `tests/safety_generated.inc`・`safety_generated_four.inc` に対して） | 別の channel・出力の抜け・足し・宣言したピンの `Pin`・利用者の `Outputs`・`&mut T` / `T` を返す API・safe なコードからの生成コード用の入口がコンパイルできること、`SafeSlot` を割り込みから使う例・出力 4 本の宣言がコンパイルできないこと |
| rp1-build `safety::tests` | 表の生成（EN 先頭、FUNCSEL、pad）、E7 の拒否（出力 5 本を含む）、生成コード、宣言の無い時の 1 行、生成した試験用のコードが最新であること |
| rp1-rt `with_safety_the_state_goes_through_the_hook_after_the_details` | hook の位置（詳細の後、STATE の store を hook が持つ） |
| cargo-rp1 `safety_path::tests`、NOTE の読みの試験（`lib.rs`）、`lab/safe-outputs/test_static_check_agreement.py` | `cargo rp1 check` / `build` の常駐の規則（§4）: SysTick ベクタからの直接の分岐と thunk の辿り方、常駐部の外の行き先・間接分岐・lr を戻さない出口・関数の外への分岐表・常駐でないデータ・表の配置での失敗、link した像での配線（`tests/code_sections.rs`）、SAFETY レコードの無い像の拒否、lab の検査との一致 |
| `lab/safe-outputs/static_check.py`（CI の firmware 行） | handler・そこから呼ぶ関数・表・行の配置、常駐部の外への分岐、間接分岐、データの番地 |
| 実機 `lab/lease` | §1.1 と §5 の lease の行。未実行（HYP） |
| 実機 `lab/safe-outputs`（測定 2 と刺激）、`lab/safe-outputs-early`（prepare の前の arm） | §5 の UNKNOWN の値と各行の上限。HW、2026-12-04。診断の boot: 全行の像は最初の 1 回が FAIL（計測器の誤り）、その後 4 回 PASS（うち 1 回は衝突と m4 の停止の上限が当時の数え方の誤りで UNPROVEN、下）。early の像は 1 回 FAIL（行の前提の誤り: 監視の最初の tick の前の `Off` を「Blocked(None) 以外」に数えた。`Off` では何も提示・release されない）、その後 2 回 PASS。counted: 1 回目は 5 つの像が PASS した後、途中の復元 boot で runner が失敗して FAIL（6 つ目の像は boot せず）。2 回目は PASS（cold boot 6 回、像ごとに 1 回、UNPROVEN なし）。2026-12-24 の counted も PASS（同じく 6 回、UNPROVEN なし）。限界: counted は像ごとに 1 boot、前提 H と PWM の settle は H のまま |

**trip と release の同時の上限をどう観測するか**: 競合する 2 者は RP1 の 2 つの core（trip する owner と、PRIMASK 内で release する監視）なので、その間 RP1 の中に
EN を標本する core が無い。trip する core の標本は trip の直前の 1 つ（stamp の数 µs 前）と、自分の FORCE が終わった後のものだけで、標本の間隔は約 10 µs。
m4 で終わる EN のパルス（HW で 0.4〜2 µs）はその間に収まり、RP1 の中からはほぼ見えない。そのため、競合の行（`collide_m4`、`collide_pulse`）と、
m2〜m4 で監視を止めた release の m4 のパルス（`release_stop_m4`）は、EN（GPIO13）に繋いだ ESP32 の入力（12.5 ns）で数える。RP1 の中の標本で数えるのは、
trip の直前の標本で EN が high だった行（`collide`、標本の分解能）だけ。ESP32 のパルスがその行の「trip の後まで high だった EN」と言える理由: m4 で FORCE した窓は、
m2 では報告を見ず m4 で見たので、RUN の store は m4 の読みより前。EN が下がるのは trip の FORCE（報告の後）か m4 の FORCE（報告を読んだ後）で、報告は trip の stamp の後に着く。
報告が m4 の後に着いた窓（`release`）でも、EN を下げるのは trip の FORCE。だから見えたパルスの終わりは trip の始まりより後で、上限 W_r + W + SLACK の対象になる。
ESP32 の記録が使えない boot では、この 3 つは UNPROVEN で、PASS はこの上限について何も言わない。
