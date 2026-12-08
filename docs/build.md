# ビルドの流れ（設計 E、2026-10-23 草案）

宣言から起動一式までを、利用者は `cargo rp1 build` 1 回で作る。中でやることと、各段階で止める検査を決める。

## 1. 道具

| 道具 | 種類 | 役割 |
|---|---|---|
| `rp1-build` | ライブラリ（ファーム crate の build.rs から呼ぶ） | 宣言とボード表を読み、型・linker script・note・overlay を生成する |
| `cargo-rp1` | cargo のサブコマンド（ホストで動く） | ファームのビルド、ELF 検査、overlay の試し当て、起動一式の組み立て、配置、実機の起動と表示 |
| `rp1boot` | ローダー（aarch64、no_std） | 起動一式の一部。ビルド済みを配布し、ソースからも作れる（§5） |

## 2. `cargo rp1 build` の段階

```
① 宣言の検査と生成（build.rs → rp1_build::configure）
② ファームのコンパイルとリンク（cargo build --target thumbv7m-none-eabi --release）
③ ELF 検査（cargo-rp1）
④ overlay の試し当て（cargo-rp1）
⑤ 起動一式の組み立て（cargo-rp1）
```

### ① 宣言の検査と生成（build.rs）

入力: ファーム crate の `Cargo.toml`（`[package.metadata.rp1]`）、`rp1-build` 同梱のボード表。

| 出力（`OUT_DIR`） | 中身 | 使い道 |
|---|---|---|
| `rp1.rs` | `Proc0Resources` / `Proc1Resources`、shm のハンドル型、note と overlay のバイト列（`#[link_section]` 付き static） | `rp1_rt::bind!()` が include する |
| `rp1-layout.x` | 共有 SRAM（イメージ 48 KiB / link ページ 16 KiB / 予約）、ISRAM・DSRAM（共通イメージ、スタック）、`.note.rp1` と `.rp1.dtbo` を非ロードの節に置く指定、予算の `ASSERT` | `cargo:rustc-link-arg=-T…` |
| `70-rp1.rules` | UIO ノードの udev ルール（宣言の `uio_group` に `rp1:*` を 0660、`rp1:header` を 0440） | `cargo rp1 build` が最後に `udev rules for group <group>: <パス>` の 1 行で場所を示す。`lab/realos/prepare-rootfs.sh` の `UIO_RULES` に渡せる |
| `cargo:rustc-cfg` | `rp1_log` | `log!` 等の条件分岐 |
| `cargo:rerun-if-changed` | Cargo.toml、ボード表 | 再生成の条件 |

- 宣言のエラー（declaration-and-note.md §1.4）はここで止める。
- overlay は rp1-build が FDT を直接書き出す（`dtc` に依存しない）。外部参照は `__fixups__`、内部参照は `__local_fixups__` に入れる。
- 生成物はすべて決定的（同じ宣言・同じボード表なら同じバイト列）。note の FIRMWARE レコードのソースハッシュは git から取り、取れなければ 0。

### ② コンパイルとリンク

- ターゲットは `thumbv7m-none-eabi`、**stable の Rust** で作れることを条件にする（`global_asm!`、`#[unsafe(naked)]` は stable）。
- `rp1-rt` の `link.x` が `rp1-layout.x` を INCLUDE する。
- 予算超過（共有 SRAM のイメージ 48 KiB、DSRAM のスタック + static、ISRAM の共通イメージ 8 KiB）は linker の `ASSERT` で止まる。

### ③ ELF 検査（確実に分かることだけ、design.md §5.2）

| 検査 | 方法 | 結果 |
|---|---|---|
| 予算 | 節のアドレスと大きさを領域と比べ、使用量を表で表示 | 超過はエラー（② と同じ内容を分かりやすく） |
| 共有 SRAM 上の LDREX/STREX | 逆アセンブルし、LDREX/STREX のアドレスレジスタが同じ基本ブロック内で 0x2000_0000..0x2001_0000 の定数（`movw/movt`、リテラル）から来ていればエラー。出所が分からないものは数えて表示 | 型と配置が主な保証なので、これは補助 |
| `#[shared]` の節の中身 | `.shared*` 節のシンボルが `SharedSafe` の型だけから来ているか（rp1-rt のマクロが付ける印で確認） | 印の無いものはエラー |
| note と overlay | `.note.rp1` の CRC・形式、`.rp1.dtbo` が FDT として読めること | 壊れていればエラー |
| 禁止事項 | watchdog TRIGGER（0x4015_4000 bit31）などの禁止アドレスへのリテラル | 警告（AGENTS.md の禁止事項に対応） |

### ④ overlay の試し当て

- ボード表に、対応するカーネル系列ごとの基準 DTB（Raspberry Pi の配布物、`__symbols__` 付き）の SHA-256 と入手先を持たせる。
  手元にあれば libfdt（`fdtoverlay` と同じ実装）で当て、参照が全部解決すること・RP1 所有のノードが無効になることを確かめる。
- 基準 DTB が手元に無ければ警告して先へ進む（CI では必須にする）。

### ⑤ 起動一式の組み立て

`cargo rp1 bundle <elf> --kernel <Image[.gz]> [--initramfs <file>]` が、リンク済みの ELF から次を書く（STATIC）。

```
<出力先>/
  rp1-bundle.img  rp1.elf  config.txt  cmdline.txt  [rp1boot.img]
  manifest.txt   束の id と各ファイルの SHA-256
```

順序は ELF → 束 → cmdline.txt。cmdline.txt は束の id から作るトークン `rp1.bundle=` を末尾に持つので、束（と中の ELF・note）より
後でしか決まらない。config.txt・cmdline.txt のハッシュは note に入れない（BOOT レコードのハッシュは 0。declaration-and-note.md §2.2・§4）。

本来のカーネルと initramfs は利用者が用意し、`--kernel` / `--initramfs` で渡す（束に入る）。

## 3. 他のサブコマンド

| コマンド | すること |
|---|---|
| `cargo rp1 check --dtb <file> [--allow-boot-disable]` | 実際の DTB（ファームが渡す DTB に config.txt の overlay を当てたもの）に overlay を当て、ローダーと同じコード（`rp1_dt::check::enforce`）で起動時に無効化されるノードを予測して表示する。衝突による無効化は既定で失敗（`--allow-boot-disable` で警告）、ローダーが停止する場合（保護ノード・`on_conflict = "refuse"`）は常に失敗。gpiomem 方針だけの無効化は表示のみ。環境変数 `RP1_BOARD_DTB` を与えるとビルド（build.rs）も同じ予測で止まる（STATIC） |
| `cargo rp1 check --budget <budgets.toml> <name>` | 共有 SRAM 像・ISRAM・DSRAM（静的 + 宣言した stack の大きい方）・宣言領域の link ページが `[<name>]` の `image` / `isram` / `dsram` / `link_page` を超えるか、NOTE の所有ブロックが `owns` と違うと失敗する。NOTE の FIRMWARE にある package 名と宣言ハッシュは `package` と `declaration_sha256` に一致する必要がある。表が無い名前も失敗。上限そのものも、像 8,192 B・ISRAM 1,024 B・DSRAM 1,024 B の空きと、次の wire で予定する配置（0x200 から SCMI の 0x17c0 まで、5,568 B）を割る値は書けない。床は決めで測定値ではない（像と ISRAM は設計の線を全像に広げたもの、DSRAM は ISRAM からの類推）。stack の使用量は見ない（STATIC） |
| `cargo rp1 check --require-schema <n> --require-source <commit>` | NOTE の版と source commit（40 桁）が違う像を拒否する（STATIC） |
| `cargo rp1 check`（常時） | 常駐部（`#[rp1_rt::resident]`、link.x の `__rp1_resident_text`〜`__rp1_resident_text_end`）の関数数と、そこから常駐でない関数への直接呼び出し（呼び出し元と呼び出し先の組）の数を表示し、0 でなければ組を列挙して警告する。`--budget` の行に `resident_calls`（記録した基準値）があれば数をそれと並べて表示し、超えたら警告する。どちらも失敗にはしない。呼び出しグラフは自動 ISRAM 配置と同じ直接分岐の解析で、間接呼び出しは数えない（STATIC） |
| `cargo rp1 check`（常時）: hot exits | ISRAM の関数内のループの完了した毎回の反復、または ISRAM のハンドラの戻る毎回の進入で必ず実行され、ISRAM の外へ出る呼び出し（hot exit）と、同じ位置の間接呼び出し、待ちの後の hot exit（第 2 階層）、ISRAM の外にあるベクタハンドラを数えて表示する。規則・失敗にする場合・上限は [hot exit の検査](#hot-exit-の検査)（STATIC） |
| `cargo rp1 check --hot-exits <n>` ほか | `--hot-exits` `--hot-indirect` `--hot-after-wait` `--handlers-outside-isram` のどれかを渡すと、それぞれの数が上限を超える像を拒否する。渡さなかった種類の上限は 0（[hot exit の上限](#hot-exit-の上限)、STATIC） |
| `cargo rp1 deploy --tftp <dir>` / `--sd <mount>` | 起動一式を置く。上書き前に退避し、SHA-256 を表示する |
| `cargo rp1 run` | deploy → 再起動のフック（利用者が設定するコマンド。例: `cm5ctl.py force-boot`）→ UART の表示（`log!` の UART0 と Linux コンソール） |
| `cargo rp1 size` | ③ の予算表だけを表示 |
| `cargo rp1 note <elf>` | note を人が読める形で表示 |

排他命令の検査では、`TBB` / `TBH` の添字の上限を命令列から求め、読み取り専用の表から分岐先を得る。
呼び出し元で確定する引数や、スタックを経由する列挙型の値の範囲は追跡しない。分岐先が確定できない場合は、
命令で到達可能な範囲にレジスタの値が不明な経路を加えるため、別の関数にある排他命令も拒否することがある（STATIC）。

`check --dtb` に渡す DTB は、ファームが渡す DTB に config.txt の `dtoverlay=` を同じ順で当てたもの。例（CM5 Lite、D0 ステップ、
Linux の UART1）:

```sh
fdtoverlay -i bcm2712-rpi-cm5l-cm5io.dtb -o merged.dtb \
    overlays/bcm2712d0.dtbo overlays/uart1-pi5.dtbo
cargo rp1 check target/thumbv7m-none-eabi/release/<app> --dtb merged.dtb
```

予測はローダーと同じコードを使うが、入力まで同じとは限らない。ファームは overlay の後にも DTB を書き換える（`dtparam=`、`/chosen`、
メモリなど）ので、`fdtoverlay` で作った merged.dtb がファームの渡す DTB と同じときだけ、予測は起動時の結果と一致する。
例（HW 2026-10-30、各 cold boot ×1）: lab ファームに `uart3-pi5` → serial@3c000 と gpiomem、`gpio-led,gpio=22` → leds ノード・led・
gpiomem を、予測どおり rp1boot が無効化した。

起動後の `/sys/firmware/fdt` は rp1boot が overlay と無効化を済ませた後の木なので使えない（`/rp1-firmware` があれば
`check --dtb` はエラーにする）。

設定（再起動のフック、シリアルポート、TFTP の置き場所）はワークスペースの `.cargo/rp1.toml` に置く（利用者の環境ごとの値で、
ファームの宣言とは分ける）。

### hot exit の検査

`cargo rp1 check` は常に hot exit を数える（STATIC）。
hot exit は、ISRAM の関数内の自然ループの完了した毎回の反復、または ISRAM に置かれたベクタハンドラの戻る毎回の進入で必ず実行され、
ISRAM の外へ出る呼び出しである。
直接呼び出し・末尾呼び出し・long-branch thunk 経由の呼び出しを含む。
この検査の目的は、ホットな経路から共有 SRAM への意図しない呼び出しを見つけることである。

数えるものは 4 種類。

| 種類 | 上限のキー / オプション | 中身 |
|---|---|---|
| hot exit | `hot_exits` / `--hot-exits` | 下のループの規則・ハンドラの規則で毎回実行される、ISRAM の外への直接呼び出し |
| hot な間接呼び出し | `hot_indirect` / `--hot-indirect` | 同じ位置の間接呼び出し（`blx rN`、`bx rN`）。呼び出し先が分からないので、何を呼んでも数える |
| 待ちの後の hot exit（第 2 階層） | `hot_after_wait` / `--hot-after-wait` | [待ちの規則](#待ちの規則第-2-階層)で毎回実行される、ISRAM の外への呼び出し（直接・間接とも） |
| ISRAM の外のハンドラ | `handlers_outside_isram` / `--handlers-outside-isram` | ISRAM の外にあり、宣言された共有 SRAM の領域にもないベクタハンドラ |

表示は `STATIC: <n> hot exits …, <m> hot indirect calls …, <k> hot exits after a wait …, <h> vector handlers outside ISRAM …; <d> vector handlers in the declared shared-SRAM region (not counted)` の 1 行。
続けて、数えたものを 1 件ずつ（ISRAM 関数 -> 呼び出し先、呼び出し位置、ループ先頭またはハンドラ。ハンドラは関数とベクタ）列挙し、
宣言された共有 SRAM のハンドラも `declared shared-SRAM handler:` として列挙する。

判定は ISRAM の各関数の制御フローグラフによる。同じ先頭への後退辺は 1 つのループにまとめる。

#### ループの規則

- 条件実行でない呼び出しが、ループのすべての latch（後退辺の元）を支配すれば hot exit になる。
- latch に達する前にループを出る最後の反復は含まない。

#### ハンドラの規則

- 条件実行でない呼び出しが、ハンドラのすべての戻り（戻り命令と、戻りうるコードへの末尾呼び出し）を支配すれば hot exit になる。
  戻る進入はどれもその呼び出しを実行する。
- 異常な終わり（トラップ、戻らない呼び出し、抜けられないループ）で終わる経路は戻る進入ではないので、呼び出しを隠さない。
  たとえば呼び出しの前に境界検査の panic 分岐があっても、その呼び出しは hot exit になる。
- 戻れないハンドラ（戻りが 1 つもない）は、代わりに止まる場所（トラップと戻らない呼び出し）をすべて支配する呼び出しを数える。
  抜けられないループだけで終わるハンドラには止まる場所が無く、何も数えない。

#### 待ちの規則（第 2 階層）

- 待ちのループが外側のループと同じ先頭を持つと（フラグを待ってから呼ぶサービスループ）、呼び出しは待ちの latch を支配しないので、
  ループの規則では hot exit にならない。
- 条件実行でない呼び出しが、ループの latch のいくつかを支配し、残りの latch のどれにも支配されれば、待ちの後の hot exit として数える。
  残りの latch の後退辺は呼び出しより前で取られる（待ち・再読み出し）ので、待ちを抜けた反復はどれもその呼び出しを実行する。
- 待ちのループが別の先頭を持つ同じ形は、ループの規則で hot exit になる。どちらになるかはコード配置で決まるので、両方を上限に掛ける。
- 呼び出しの後の判断で別の経路が後退する形（`if !x { continue }` で呼び出しを迂回する latch。その latch は呼び出しを支配せず、呼び出しにも支配されない）は、
  どちらの階層にも入らない。

#### ISRAM の関数を呼ぶ場合（引き継ぎ）

- ISRAM の関数を呼ぶ箇所は、その関数が毎回実行する外への呼び出しを引き継ぐ。深さは問わない。
- 毎回とは、その関数のすべての戻りを支配すること（戻れない関数では、止まる場所をすべて支配すること）。ループからでもハンドラからでも同じ。
- ISRAM の外の関数は、戻らないことを命令列から証明したとき（panic など）だけ戻らないとみなす。

#### ISRAM の外のハンドラ

- ベクタハンドラが ISRAM の外にあると、そのハンドラは進入のたびに共有 SRAM から実行される。ISRAM の関数ではないので、上の規則の対象にならない。
- 宣言された共有 SRAM の領域（`__scold..__ecold`。`#[interrupt(.., sram)]`、`#[rp1_rt::resident]`、`#[rp1_rt::cold]` がコードを置く所）にあるハンドラは、
  ソースで共有 SRAM に置くと宣言したものとして、数えずに列挙する。
  既定の像では、PERSTn 検出（IRQ53、`#[resident]`）、proc0 が提供する SCMI サーバー（IRQ57、`#[resident]`）、未使用ベクタの既定ハンドラ（`#[cold]`）がこれに当たる。
- それ以外の、ISRAM の外のハンドラ（リンカスクリプトの割り当てや `export_name` で `.text` の関数をベクタに置いたもの）を数える。

#### 見ないもの

- 共有 SRAM への **データ** アクセス。検査するのは呼び出しだけで、ホットな経路が共有 SRAM の `.rodata` の表・リテラル・`static` を読み書きしても数えない。
- 条件が実行時に常に真になる呼び出し。
- 共有 SRAM にあるループ。
- 間接呼び出しを通じた再帰。

#### 分岐表（`TBB` / `TBH`）の読み方と限界

- 添字の上限が証明できれば、それで表を読む。
  証明に使うのは `cmp; bhi` と、`cmp; mov; it hi; movhi` による上限の切り詰めである。
- 証明できなければ、命令の直後のデータの mapping symbol（`$d`）から次の mapping symbol までを表とする。
  このとき、すべての要素が関数内の命令を指さなければならない。
- TBB の表の最後の 1 バイトは、要素とも、奇数個の要素の後の詰め物とも読める。
  それが命令を指す場合、ISRAM の関数なら両方の読みで解析し、結果が違えば失敗する。

限界: `$d` の範囲はデータの始まりと終わりを記録するだけで、要素数は記録しない。
範囲の中の詰め物が要素として読めると、無い経路が加わり、hot exit を隠しうる。
該当する詰め物は、`.balign` による 2 バイト以上の詰め物と、両方の読みを比べない共有 SRAM の関数の 1 バイトである。
このチェックはホットな経路から共有 SRAM への意図しない呼び出しを見つける lint であり、作為的な配置に対する証明ではない。

#### 失敗にする場合

次のものを含む ISRAM 関数は、関数名を挙げて失敗する。

- 読めない表
- その他の PC への書き込み
- 既約でない制御フロー
- 命令の途中への分岐
- データへ流れ込むコード
- ISRAM の関数の先頭以外への呼び出し・分岐・ベクタ（共有 SRAM のコードからのものを含む）
- ISRAM の関数を通る再帰: 直接呼び出しと末尾呼び出しの循環で、ISRAM の関数を 1 つでも含むもの。条件付きの再帰も、共有 SRAM の関数を挟む循環も含む。
  各段は、どの関数のグラフにも無いループの 1 周なので、解析しない。

#### hot exit の上限

- `--hot-exits <n>`、`--hot-indirect <n>`、`--hot-after-wait <n>`、`--handlers-outside-isram <n>`:
  どれか 1 つでも渡すと検査を有効にし、数が上限を超える種類があれば、その種類をすべて列挙して像を拒否する。
  渡さなかった種類の上限は 0（STATIC）。
- `--budget` の行の `hot_exits`、`hot_indirect`、`hot_after_wait`、`handlers_outside_isram`: 同じ規則の上限。
  どれか 1 つでもあれば 4 種類とも数を並べて表示し、超えたら失敗する。`resident_calls` と違い、警告ではない（STATIC）。
  `hot_exits = 0` だけの行は、4 種類とも 0 を求める。
- どのキーも無い行は表示だけで、判定しない（STATIC）。
- CI は全行で `--hot-exits` を渡す（既定 0）。0 でない上限を持つ行は、`.github/workflows/ci.yml` の行ごとの値とその注記を参照。

## 4. Linux 側のアプリ

- `rp1-linux` は普通の std の crate。ターゲットは `aarch64-unknown-linux-gnu`（または musl）。
- note は実行時に DT のコピー（`/proc/device-tree/rp1-firmware/rp1,note`）から読むので、ビルド時にファームの ELF は要らない。
  型は `protocol` crate を共有するので、食い違いはコンパイル時と open 時（型 ID）に分かる。

## 5. ローダー（rp1boot）の作り方

- 起動一式にはビルド済みの `rp1boot.img` を入れる（`rp1boot-bin` crate に同梱し、版と SHA-256 を固定）。
- ソースから作る場合は `cargo build -p rp1boot --target aarch64-unknown-none-softfloat --release` と
  `llvm-objcopy -O binary`。旧 PoC は nightly と `-Z build-std` を使っていたが、**rp1boot は stable と rustup 配布の
  `aarch64-unknown-none-softfloat` の core/alloc で作れる**（2026-10-29、STATIC + HW）。
- overlay の適用は C の libfdt ではなく純 Rust の `rp1-dt`（`fdtoverlay` との一致をホストで試験）。`cargo rp1 check --dtb` も同じコード。
- 起動一式は今は `cargo rp1 bundle <rp1.elf> --kernel <Image[.gz]> [--initramfs F] [--loader rp1boot.img] [--cmdline ..] [--config-extra ..] --out DIR`
  で作る（`cargo rp1 build` への統合と宣言 `boot.*` からの生成は TODO）。

## 6. CI（ホストだけで回すもの）

- `rp1-proto` の単体試験（リング・SeqLock・overwrite の追い越し・型 ID）。
- `rp1-build` の生成物のゴールデン試験（宣言の例 → rp1.rs / layout / note / overlay / config.txt のバイト列）と、宣言エラーの負例。
- 例のファームを ③ まで通す。④ は基準 DTB を CI のキャッシュに置いて必須にする。
- 実機の試験は CI に入れない（`cargo rp1 run` と手順書で行う）。

## 7. 決めたいこと（設計 E の論点）

1. 道具は「build.rs 用ライブラリ（rp1-build）」と「cargo サブコマンド（cargo-rp1）」の 2 つ（案）。
2. ファームもローダーも stable の Rust で作る（案。ローダーは要確認）。
3. 起動一式には、ビルド済みのローダーを入れる（案）。ソースからのビルドは選択式。
4. 利用者の環境ごとの設定（再起動のフック、シリアルポート、TFTP の場所）は `.cargo/rp1.toml`（案）。
