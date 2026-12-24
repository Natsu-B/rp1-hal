# ビルドの流れ（設計 E、2026-10-23 草案）

宣言から起動一式までを、利用者は `cargo rp1 build` と `cargo rp1 bundle` で作る。中でやることと、各段階で止める検査を決める。

## 1. 道具

| 道具 | 種類 | 役割 |
|---|---|---|
| `rp1-build` | ライブラリ（ファーム crate の build.rs から呼ぶ） | 宣言とボード表を読み、型・linker script・note・overlay を生成する |
| `cargo-rp1` | cargo のサブコマンド（ホストで動く） | ファームのビルド、ELF 検査、overlay の試し当て、起動一式の組み立て。配置、実機の起動と表示は未実装 |
| `rp1boot` | ローダー（aarch64、no_std） | 起動一式の一部。ソースから作る。ビルド済みの配布は案（§5） |

## 2. ビルドから起動一式までの段階

```
① 宣言の検査と生成（build.rs → rp1_build::configure）
② ファームのコンパイルとリンク（cargo build --target thumbv7m-none-eabi --release）
③ ELF 検査（cargo-rp1）
④ overlay の試し当て（任意、cargo rp1 check <elf> --dtb <file>）
⑤ 起動一式の組み立て（cargo rp1 bundle）
```

### ① 宣言の検査と生成（build.rs）

入力: ファーム crate の `Cargo.toml`（`[package.metadata.rp1]`）、`rp1-build` 同梱のボード表。

| 出力（`OUT_DIR`） | 中身 | 使い道 |
|---|---|---|
| `rp1.rs` | `Proc0Resources` / `Proc1Resources`、shm のハンドル型、note と overlay のバイト列（`#[link_section]` 付き static） | `rp1_rt::bind!()` が include する |
| `rp1-layout.x` | 共有 SRAM（イメージ 48 KiB / link ページ 16 KiB / 予約）、ISRAM・DSRAM（共通イメージ、スタック）、`.note.rp1` と `.rp1.dtbo` を非ロードの節に置く指定、予算の `ASSERT` | `cargo:rustc-link-arg=-T…` |
| `70-rp1.rules` | UIO ノードの udev ルール（宣言の `uio_group` に `rp1:*` を 0660、`rp1:header` を 0440） | `cargo rp1 build` が最後に `udev rules for group <group>: <パス>` の 1 行で場所を示す。`lab/realos/prepare-rootfs.sh` の `UIO_RULES` に渡せる |
| `cargo:rustc-cfg` | `rp1_log` | `log!` 等の条件分岐 |
| `cargo:rerun-if-changed` | Cargo.toml、指定した DTB など | 再生成の条件 |

- 宣言のエラー（declaration-and-note.md §1.4）はここで止める。
- overlay は rp1-build が DTS を生成し、`dtc -@` でコンパイルする。
- 生成物はすべて決定的（同じ宣言・同じボード表・同じ commit なら同じバイト列）。note の FIRMWARE レコードのソースハッシュは git の HEAD から取り、取れなければ 0。
  そのため commit が違うとコードが同じでも像は違う: note の commit（20 B）と CRC、`.rp1.dtbo` が持つ note の写し、link コードが出す像では `.rodata` の note の SHA-256（32 B）。
  2 つの commit の像を比べるときはこれらのバイトを除く。

### ② コンパイルとリンク

- ターゲットは `thumbv7m-none-eabi`、**stable の Rust** で作れることを条件にする（`global_asm!`、`#[unsafe(naked)]` は stable）。
- `rp1-build` が `rp1-rt` の `link.x` を組み込んだ `rp1-layout.x` を linker に渡す。
- 予算超過（共有 SRAM のイメージ 48 KiB、DSRAM のスタック + static、ISRAM の共通イメージ 8 KiB）は linker の `ASSERT` で止まる。

### ③ ELF 検査（確実に分かることだけ、design.md §5.2）

| 検査 | 方法 | 結果 |
|---|---|---|
| 予算 | 節のアドレスと大きさを領域と比べ、使用量を表で表示 | 超過はエラー（② と同じ内容を分かりやすく） |
| LDREX/STREX の対象 | 逆アセンブルし、関数をまたいでレジスタの値を追う（下の「既知の前提」）。どの経路でも private DSRAM を指すと示せない排他命令（アドレスが分からない、DSRAM の外）はエラー。知らない綴りの排他命令、条件の付いていない IT ブロックの命令（`bkpt` を除く）、像の中で関数の入口でない所への `bl` / `blx` もエラー | 型と配置が主な保証なので、これは補助 |
| `#[shared]` の節の中身 | ELF では検査しない。`#[shared]` は型が `SharedSafe` であることをコンパイル時に要求する（`rp1-macros`）。`#[unsafe(link_section = ".shared")]` を手で付けた static はこの検査を通らず、印も無いので `cargo rp1 check` は区別できない | マクロ経由はコンパイルエラー。手書きの節指定は検査の外 |
| note と overlay | `.note.rp1` の CRC・形式、`.rp1.dtbo` が FDT として読めること | 壊れていればエラー |
| 禁止事項（案、未実装） | watchdog TRIGGER（0x4015_4000 bit31）などの禁止アドレスへのリテラル | 警告（AGENTS.md の禁止事項に対応） |

### ④ overlay の試し当て

- 案（未実装）: ボード表に、対応するカーネル系列ごとの基準 DTB（Raspberry Pi の配布物、`__symbols__` 付き）の SHA-256 と入手先を持たせる。
  現在は `cargo rp1 check <elf> --dtb <file>` または build.rs の `RP1_BOARD_DTB` で指定した DTB に `rp1-dt` で当て、起動時の結果を予測する（STATIC）。
- DTB の指定が無ければ試し当ては行わない。

### ⑤ 起動一式の組み立て

`cargo rp1 bundle <elf> --kernel <Image[.gz]> [--initramfs <file>] [--loader rp1boot.img] --out <dir>` が、リンク済みの ELF から次を書く（STATIC）。

```
<出力先>/
  rp1-bundle.img  rp1.elf  config.txt  cmdline.txt  [rp1boot.img]
  manifest.txt   束の id と各ファイルの SHA-256
```

順序は ELF → 束 → cmdline.txt。cmdline.txt は束の id から作るトークン `rp1.bundle=` を末尾に持つので、束（と中の ELF・note）より
後でしか決まらない。config.txt・cmdline.txt のハッシュは note に入れない（BOOT レコードのハッシュは 0。declaration-and-note.md §2.2・§4）。

出力先に同名のファイルがあれば置き換える。`--loader` なしで出力先に `rp1boot.img` があれば、何も書かずに失敗する（manifest.txt に載らない古いローダーが残るため）。
`--config-extra` は、固定の行が決めるキー（`kernel`、`initramfs`、`auto_initramfs`、`arm_64bit`、`enable_uart`）と `kernel_address`、`cmdline` を拒否する。行頭の空白は無視して判定する（STATIC、ホスト試験）。

本来のカーネルと initramfs は利用者が用意し、`--kernel` / `--initramfs` で渡す（束に入る）。

## 3. 他のサブコマンド

| コマンド | すること |
|---|---|
| `cargo rp1 c-header --types <package> [--features <names>] [--no-default-features]` | 指定したパッケージの `Types` リストから [C11 ヘッダ](c-client.md#generate-message-declarations) を標準出力に書く（STATIC） |
| `cargo rp1 check <elf> --dtb <file> [--allow-boot-disable]` | 実際の DTB（ファームが渡す DTB に config.txt の overlay を当てたもの）に overlay を当て、ローダーと同じコード（`rp1_dt::check::enforce`）で起動時に無効化されるノードを予測して表示する。衝突による無効化は既定で失敗（`--allow-boot-disable` で警告）、所有検査でローダーが停止する場合（保護ノード・`on_conflict = "refuse"`）と、対応する AON pinctrl の compatible が DTB に無い場合は常に失敗。カーネル・initramfs などの配置（RAM の範囲、予約との重なり）は起動時に決まるので予測しない。gpiomem 方針だけの無効化は表示のみ。環境変数 `RP1_BOARD_DTB` を与えるとビルド（build.rs）も同じ所有検査の予測で止まる（AON pinctrl は見ない）（STATIC） |
| `cargo rp1 check <elf> --budget <budgets.toml> <name>` | 像を `budgets.toml` の `[<name>]` の行と比べ、大きさ・NOTE・hot exit の上限を超えれば失敗する。キー・上限の読み方・失敗時の表示は [予算の検査](#予算の検査)（STATIC） |
| `cargo rp1 check <elf> --require-note-version 0x204 --require-source <commit>` | NOTE の版と source commit（40 桁）が違う像を拒否する（STATIC） |
| `cargo rp1 check <elf>`（常時） | 常駐部（`#[rp1_rt::resident]`、link.x の `__rp1_resident_text`〜`__rp1_resident_text_end`）の関数数と、そこから常駐でない関数への直接呼び出し（呼び出し元と呼び出し先の組）の数を表示し、0 でなければ組を列挙して警告する。`--budget` の行に `resident_calls`（記録した基準値）があれば数をそれと並べて表示し、超えたら警告する。どちらも失敗にはしない。呼び出しグラフは自動 ISRAM 配置と同じ直接分岐の解析で、間接呼び出しは数えない（STATIC） |
| `cargo rp1 check <elf>`（常時）: 安全出力の常駐 | NOTE の SAFETY レコード（[declaration-and-note.md](declaration-and-note.md) §2.2）が安全出力を宣言する像だけ。`cargo rp1 build` も最後の link の後に同じ規則を当てる。根は 2 つの SysTick ベクタ（各コアの表の 15 番）が入れる handler で、`__rp1_p0_SysTick` / `__rp1_p1_SysTick` の大きさのある関数であること、全体が常駐 ISRAM にあること、命令があることを求める。core 終了の hook `__rp1_safety_end` は単独の関数として像にあるときだけ根に加わる（たいてい inline される）。根から直接の分岐（`b`、`bl`、即値の `blx`、`cbz` / `cbnz`、条件つきも）を逆アセンブルの番地で辿り、linker の長距離 thunk（`movw` / `movt` / `bx ip`）は本体を確かめて行き先へ進む。届く関数（thunk も）は全体が常駐部（常駐 ISRAM か常駐 text）に収まること、読めない行き先と大きさのある関数に属さない行き先は失敗。失敗は根からの経路を挙げる。辿らないもの: アプリの `Safe::service` の経路（owner のスレッドか IRQ）、`__rp1_safety_end` が畳み込まれた終了の処理（`finish`、panic、fault）。届く関数にはさらに、間接分岐が無いこと、入った時の lr で戻ること、分岐表の行き先が同じ関数の命令であること、作るデータの番地が常駐の static などにあることを求め、生成した表と行の配置も調べる。確かめられない形の命令は拒否する。規則の一覧と前提は [safety.md](safety.md) §4。SAFETY レコードの無い NOTE は読めず、失敗する。方針: 安全出力のある像は release の opt-level（`"s"`）で作り、`"z"` は扱わない（根拠: `"z"` で作った lab/safe-outputs の像は gate の補助関数が常駐部の外に出て、この規則で拒否された）。上の常駐部の警告（`resident_calls`、`resident_reach`）は失敗にしない報告のまま（STATIC） |
| `cargo rp1 check <elf>`（常時）: hot exits | ISRAM の関数内のループの完了した毎回の反復、または ISRAM のハンドラの戻る毎回の進入で必ず実行され、ISRAM の外へ出る呼び出し（hot exit）と、同じ位置の間接呼び出し、hot exit の候補、ISRAM の外にあるベクタハンドラを数えて表示する。規則・失敗にする場合・上限は [hot exit の検査](#hot-exit-の検査)（STATIC） |
| `cargo rp1 check <elf> --hot-exits <n>` ほか | `--hot-exits` `--hot-indirect` `--hot-candidates` `--handlers-outside-isram` のどれかを渡すと、それぞれの数が上限を超える像を拒否する。渡さなかった種類の上限は 0（[hot exit の上限](#hot-exit-の上限)、STATIC） |
| 案（未実装）: `cargo rp1 deploy --tftp <dir>` / `--sd <mount>` | 起動一式を置く。上書き前に退避し、SHA-256 を表示する |
| 案（未実装）: `cargo rp1 run` | deploy → 再起動のフック（利用者が設定するコマンド。例: `cm5ctl.py force-boot`）→ UART の表示（`log!` の UART0 と Linux コンソール） |
| 案（未実装）: `cargo rp1 size` | ③ の予算表だけを表示 |
| 案（未実装）: `cargo rp1 note <elf>` | note を人が読める形で表示 |

排他命令の検査では、`TBB` / `TBH` の添字の上限を命令列から求め、読み取り専用の表から分岐先を得る。
呼び出し元で確定する引数や、スタックを経由する列挙型の値の範囲は追跡しない。上限が無い場合は、命令の直後のデータの
mapping symbol（`$d`）から次の mapping symbol までを表として読み、すべての要素が表より後ろの命令に着くなら、各要素へ
その時点のレジスタの値のまま進む（別の関数へ着く要素も同じ）。TBB の最後の 1 バイトは詰め物でもありうるので、命令に着くときだけ数える。
表が読めない場合（`$d` が無い、要素が読めない、命令でない所に着く要素がある）は、命令で到達可能な範囲にレジスタの値が不明な経路を加える。
このため、別の関数にある排他命令も拒否することがある（STATIC）。

この検査が置く前提（既知の前提、STATIC）:

- 呼び出し規約は前提にしない。`bl` / `blx` の後は、条件付きで実行されないかもしれない呼び出しも含め、どのレジスタの値と上限も分からないものとして扱う
  （opt-level `"z"` の machine outliner が作る `OUTLINED_FUNCTION_*` は r5 などを書き、veneer やレジスタ経由の呼び出しでは名前から行き先が分からない）。
  排他命令のアドレスは、最後の呼び出しの後で求めたものだけが証明になる。
- 条件付き実行は、GNU objdump が IT ブロックの命令に付ける条件の接尾辞から読む。GNU objdump は IT ブロックが条件付きにする命令すべてに条件を付ける
  （`bkpt` は条件に関係なく実行され、条件なしで印字される。モデル化していないので、すべての値を忘れる）。
  条件の付いたモデル化した命令（書き戻しの無いもの）だけは、実行しない場合もあるものとして、実行したときに書くレジスタの値を忘れる。
  モデル化していない命令と書き戻しは、条件の有無にかかわらず、すべての値を忘れる。
  IT ブロックの中に条件の無い命令（`bkpt` 以外）が印字されていれば（別の逆アセンブラなど）、検査はエラーにする。
- 制御の流れは逆アセンブルから読む。関数に入るのは入口（見出し）と直接の呼び出しの行き先からだけで、何も分からない状態から始める。
  ELF の検査では、即値の `bl` / `blx` の行き先が像の読み込まれる section の中にあれば、ベクタと同じく、大きさのある関数の記号の先頭で、
  逆アセンブルした命令があることを求め、それ以外（関数の途中、32 ビット命令の 2 つ目の半語、関数の中のデータ、詰め物、局所ラベルや大きさ 0 の記号の見出し）はエラーにする。
  像の外への行き先は像のコードではないので追わず、呼び出しの直後は何も分からない状態から続ける。
  逆アセンブルだけを渡す検査（`check_exclusives`）は ELF の記号を持たないので、見出しのある命令を入口とし、見出しのある命令以外への行き先をエラーにする。
  逆アセンブルに無い番地は検査の外とみなすので、局所ラベルの見出しへの呼び出しも、詰め物やデータへの呼び出しも見逃す（ELF の検査より弱い）。
  `bx lr` と、スタックから PC を戻す形（`pop {..., pc}` など）は、呼び出しの直後へ戻るものとして扱う。手で LR を設定した分岐を呼び出しに使う、
  `pop {pc}` で関数の途中へ飛ぶ、SVC ハンドラが戻り先の PC を書き換える、といった手書きのコードはこのモデルの外にあり、
  グラフに無い経路で命令に着くことがある（別の証明済みの経路があると、それが見逃される）。コンパイラの出すコードはこの形を作らないことを前提にする（未検証の前提）。

- 上限の無い表の添字は、mapping symbol が区切る表の中にある。アセンブラが出す区切り（`$d` から次の mapping symbol まで）と TBB の詰め物の約束を信じて表の範囲とし、
  コンパイラの表の配置（1 つのデータの並び、TBB は奇数個なら 1 バイトの詰め物）ではこれが成り立つ。コンパイラの出した表なら、添字が表の外に出るのは列挙型の値が壊れた場合。
  この約束の外にある手書きのアセンブリの表（表の後ろにも添字で読むバイトを置く、表より大きな添字を使う）はこの推論に合わないので、添字の上限を命令列で示す（`cmp` と `bhi` など）。
- 添字に値か上限が分かっていて、その要素が読めない表には mapping symbol を使わず、上の到達可能な範囲すべてへの経路を加える。
- 分岐先の分からない計算分岐（`mov pc` など）は、自分の関数の中にとどまるか、別の関数にはその入口から入る。関数の範囲は逆アセンブルの見出しで、
  ELF の大きさは使わない。見出しが関数を分ける（大きさ 0 の局所記号など）と、この前提は弱くなる。表の読めない `TBB` / `TBH` にはこの前提を使わない。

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

案（未実装）: 設定（再起動のフック、シリアルポート、TFTP の置き場所）はワークスペースの `.cargo/rp1.toml` に置く（利用者の環境ごとの値で、
ファームの宣言とは分ける）。

### 予算の検査

`cargo rp1 check <elf> --budget <budgets.toml> <name>` は、像を `budgets.toml` の `[<name>]` の行と比べる。行のキー（STATIC）:

| キー | 内容 | 合わないとき |
|---|---|---|
| `package`、`declaration_sha256` | 必須。NOTE の FIRMWARE にある package 名と宣言ハッシュ（64 桁の小文字 16 進）。一致する必要がある | 失敗 |
| `owns` | 必須。NOTE の所有ブロックの一覧（ブロック名） | 違えば失敗 |
| `image`、`isram`、`dsram`、`link_page` | 必須。共有 SRAM 像・ISRAM・DSRAM（静的 + 宣言した stack の大きい方）・宣言領域の link ページの上限（B） | 超えれば失敗 |
| `hot_exits`、`hot_indirect`、`hot_candidates`、`handlers_outside_isram` | 省略できる。hot exit の 4 種類の上限。どれか 1 つでもあれば 4 種類とも判定し、無いキーの上限は 0（`hot_exits = 0` だけの行は 4 種類とも 0 を求める）。どれも無ければ判定しない。規則は [hot exit の上限](#hot-exit-の上限) | 超えれば失敗 |
| `resident_calls`、`resident_reach` | 省略できる。記録した基準値。常駐部から常駐でない関数への直接呼び出しの数と、常駐部から届く常駐でない関数の数 | 超えれば警告だけ |

上限の読み方:

- 表が無い名前、知らないキー、整数でない値は失敗する。
- 上限そのものも、像 8,192 B・ISRAM 1,024 B・DSRAM 1,024 B の空きと、次の wire で予定する配置（0x200 から SCMI の 0x17c0 まで、5,568 B）を割る値は書けない。
  床は決めで測定値ではない（像と ISRAM は設計の線を全像に広げたもの、DSRAM は ISRAM からの類推）。
- stack の使用量は見ない。

表示:

- 通ると 1 行で、大きさは `<キー> <使用>/<上限> B (<残り> left)`、hot exit は `<キー> <数> (limit <上限>)`、基準値は
  `resident_calls <数> (baseline <基準値>)` の形で並ぶ。基準値を超えた数は、その後の `warning:` の行で示す。例は
  [Getting started](getting-started.md#3-build-firmware-and-boot-set-inputs) の予算の行。
- 失敗すると、合わない項目をすべて `; ` でつないだ 1 つのエラーにする（例: `image 25700 B exceeds its 25584 B size budget`、
  `hot_indirect 1 exceeds its limit 0`、`NOTE owns blocks …, expected …`）。基準値の表示はしない。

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
| hot exit の候補 | `hot_candidates` / `--hot-candidates` | [候補の規則](#候補の規則)で、ある後退辺を通る毎回の反復で実行される、ISRAM の外への呼び出し（直接・間接とも） |
| ISRAM の外のハンドラ | `handlers_outside_isram` / `--handlers-outside-isram` | ISRAM の外にあり、宣言された共有 SRAM の領域になく、park ハンドラでもないベクタハンドラ |

表示は、4 種類の数を並べた 1 行、数えたものを 1 件ずつ（ISRAM 関数 -> 呼び出し先、呼び出し位置、ループ先頭またはハンドラ。ハンドラは関数とベクタ）、
数えないハンドラ（宣言された共有 SRAM のハンドラと park ハンドラ）を 1 件ずつ、の順。例（lab の safe-outputs。アドレスは省略）:

```text
STATIC: 2 hot exits (calls that leave ISRAM on every completed iteration of a loop in an ISRAM function or every entry of an ISRAM handler that returns), 0 hot indirect calls (indirect calls in those positions, callee unknown), 0 hot exit candidates (calls that leave ISRAM on every iteration of an ISRAM loop through a back edge, whose other back edges are taken before the call or only wait), 0 vector handlers outside ISRAM (neither in the declared shared-SRAM region nor park handlers)
  __rp1_p0_SysTick -> safe_outputs::probe::record_tick (call at 0x…; every entry of the handler that returns)
  __rp1_p1_SysTick -> safe_outputs::probe::record_tick (call at 0x…; every entry of the handler that returns)
  declared shared-SRAM handler, not counted: __rp1_p0_PCIE_OUT at 0x… (vector 69 of proc0)
  declared shared-SRAM handler, not counted: __rp1_p0_PROC_MISC at 0x… (vector 73 of proc0)
  declared shared-SRAM handler, not counted: __rp1_default_irq at 0x… (vector 16 of proc0)
```

park ハンドラは `park handler, not counted: <関数> at 0x… (vector …)` と表示する。

判定は ISRAM の各関数の制御フローグラフによる。同じ先頭への後退辺は 1 つのループにまとめる。

#### ループの規則

- 条件実行でない呼び出しが、ループのすべての latch（後退辺の元）を支配すれば hot exit になる。
- latch に達する前にループを出る最後の反復は含まない。

#### ハンドラの規則

- 条件実行でない呼び出しが、ハンドラのすべての戻り（戻り命令と、戻りうるコードへの末尾呼び出し）を支配すれば hot exit になる。
  戻る進入はどれもその呼び出しを実行する。
- 異常な終わり（トラップ、戻らない呼び出し、抜けられないループ）で終わる経路は戻る進入ではないので、呼び出しを隠さない。
  たとえば呼び出しの前に境界検査の panic 分岐があっても、その呼び出しは hot exit になる。
- 戻れないハンドラ（戻りが 1 つもない）は、代わりに止まる経路で判定する。次のすべてを支配する呼び出しを hot exit として数え、
  「every entry of the handler, on every path to where it stops: it cannot return」と表示する。
  - トラップと戻らない呼び出し。条件付きのもの（`udfeq`、条件付きの panic 呼び出し）も含む。条件が成り立つ辺で止まるからである。
  - 止まる場所に到達できないループ（park のループ）の先頭。
- 条件付きの末尾呼び出し（`bxne r3`、veneer への条件分岐）は、分岐する辺でだけ実行され、その辺で呼び出し元へ戻る。
  その辺がハンドラの唯一の戻りなら（たとえば `it ne; bxne r3; udf`: コールバックが null ならトラップ）、hot exit（間接なら hot な間接呼び出し）になる。
  条件が成り立たない側からも戻れるなら、それは迂回であり、数えない。

#### 候補の規則

- 待ちのループが外側のループと同じ先頭を持つと（フラグを待ってから呼ぶサービスループ）、呼び出しは待ちの latch を支配しないので、
  ループの規則では hot exit にならない。
- 条件実行でない呼び出しが、ループの latch の 1 つを支配し、残りの latch がそれぞれ次のどちらかなら、hot exit の候補として数える。
  - 呼び出しを支配する（その後退辺は呼び出しより前で取られる）。
  - 再試行の枝の終わり: 呼び出しを支配する分岐から、待つだけの命令（`wfe`、`wfi`、`nop`、`yield`、関数内への無条件分岐）が、それぞれ前に 1 命令だけを持って続く。
    例: `ldr; cbnz serve; wfe; b head; serve: bl cold; b head`。
- 支配する latch を通る反復はどれもその呼び出しを実行する。ただし、グラフからは、残りの後退辺が事象を待つのか、数を数えるのか、仕事を選り分けるのかは分からない。
  たとえば `subs r4, #1; bne head; movs r4, #255; bl cold; b head` は 255 回に 1 回しか呼ばないが、同じく候補になる。
  そのため候補は hot exit と別に数え、表示も「candidate: every iteration of the loop at … through the back edge at …」とする。
- 待ちのループが別の先頭を持つ同じ形は、ループの規則で hot exit になる。どちらになるかはコード配置で決まるので、両方を上限に掛ける。
- 仕事をする枝が後退する形（`if !x { n += 1; continue }` で呼び出しを迂回する latch）は、hot exit にも候補にもならない。

#### ISRAM の関数を呼ぶ場合（引き継ぎ）

- ISRAM の関数を呼ぶ箇所は、その関数が毎回実行する外への呼び出しを引き継ぐ。深さは問わない。
- 毎回とは、その関数のすべての戻りを支配すること（戻れない関数では、止まる場所をすべて支配すること）。ループからでもハンドラからでも同じ。
- ISRAM の外の関数は、戻らないことを命令列から証明したとき（panic など）だけ戻らないとみなす。

#### ISRAM の外のハンドラ

- ベクタハンドラが ISRAM の外にあると、そのハンドラは進入のたびに共有 SRAM から実行される。ISRAM の関数ではないので、上の規則の対象にならない。
- 宣言された共有 SRAM の領域（`__scold..__ecold`。`#[interrupt(.., sram)]`、`#[rp1_rt::resident]`、`#[rp1_rt::cold]` がコードを置く所）にあるハンドラは、
  ソースで共有 SRAM に置くと宣言したものとして、数えずに列挙する。
  既定の像では、PERSTn 検出（IRQ53、`#[resident]`）、proc0 が提供する SCMI サーバー（IRQ57、`#[resident]`）、未使用ベクタの既定ハンドラ（`#[cold]`）がこれに当たる。
- park ハンドラも数えずに列挙する（`park handler, not counted:`）。park ハンドラとは、入口から到達できる命令がすべて次のどれかで、
  戻りも止まる場所も無い関数である: フレームの準備（`push`、レジスタ間の `mov`）、待つだけの命令（`wfe`、`wfi`、`nop`、`yield`）、関数内への無条件分岐。
  条件実行の命令、呼び出し、その他の読み書きを含むものは park ハンドラではない。
  rp1-rt の `__rp1_default`（`push {r7, lr}; mov r7, sp; wfe; b <wfe>`）がこれに当たる。進入は 1 度で、出ていかない。
- それ以外の、ISRAM の外のハンドラ（リンカスクリプトの割り当てや `export_name` で `.text` の関数をベクタに置いたもの）を、戻るかどうかによらず数える。
  たとえば `wfe; bl service; b <wfe>` のように戻らずに事象を処理し続けるハンドラも数える。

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
  呼び出しは、各関数の入口から到達できる命令のものだけを辿る（分岐表の最後のバイトの読み方が 2 通りあれば両方。読み方が多すぎる共有 SRAM の関数はすべての命令）。
  到達できない呼び出しは循環を作らない。

#### hot exit の上限

- `--hot-exits <n>`、`--hot-indirect <n>`、`--hot-candidates <n>`、`--handlers-outside-isram <n>`:
  どれか 1 つでも渡すと検査を有効にし、数が上限を超える種類があれば、その種類をすべて列挙して像を拒否する。
  渡さなかった種類の上限は 0（STATIC）。
- `--budget` の行の `hot_exits`、`hot_indirect`、`hot_candidates`、`handlers_outside_isram`: 同じ規則の上限。
  どれか 1 つでもあれば 4 種類とも数を並べて表示し、超えたら失敗する。`resident_calls` と違い、警告ではない（STATIC）。
  `hot_exits = 0` だけの行は、4 種類とも 0 を求める。
- どのキーも無い行は表示だけで、判定しない（STATIC）。
- CI は全行で `--hot-exits` を渡す（既定 0）。0 でない上限を持つ行は、`.github/workflows/ci.yml` の行ごとの値とその注記を参照。

## 4. Linux 側のアプリ

- `rp1-linux` は普通の std の crate。ターゲットは `aarch64-unknown-linux-gnu`（または musl）。
- note は実行時に DT のコピー（`/sys/firmware/devicetree/base/rp1-firmware/rp1,note`）から読むので、ビルド時にファームの ELF は要らない。
  共有型（例: 利用者の `protocol` crate）の登録値との食い違いはファームのコンパイル時に、Linux 側との型 ID の食い違いは端点の open 時に分かる。

## 5. ローダー（rp1boot）の作り方

- 起動一式には `--loader` で指定した `rp1boot.img` を入れる（`rp1boot-bin` crate への同梱と版・SHA-256 の固定は案）。
- ソースから作る場合は `cargo build -p rp1boot --target aarch64-unknown-none-softfloat --release` と
  `llvm-objcopy -O binary`。旧 PoC は nightly と `-Z build-std` を使っていたが、**rp1boot は stable と rustup 配布の
  `aarch64-unknown-none-softfloat` の core/alloc で作れる**（2026-10-29、STATIC + HW）。
- overlay の適用は C の libfdt ではなく純 Rust の `rp1-dt`（`fdtoverlay` との一致をホストで試験）。`cargo rp1 check --dtb` も同じコード。
- 起動一式は今は `cargo rp1 bundle <rp1.elf> --kernel <Image[.gz]> [--initramfs F] [--loader rp1boot.img] [--cmdline ..] [--config-extra ..] --out DIR`
  で作る（`cargo rp1 build` への統合と宣言 `boot.*` からの生成は TODO）。

## 6. CI（ホストだけで回すもの）

- `rp1-proto` の単体試験（リング・SeqLock・overwrite の追い越し・型 ID）。
- `rp1-build` の生成物の試験（note・overlay など）と、宣言エラーの負例。
- 例のファームを ③ まで通す。④ は基準 DTB を CI のキャッシュに置いて必須にする案（未実装）。
- 実機の試験は CI に入れない（手順書で行う。`cargo rp1 run` は未実装）。

## 7. 決めたいこと（設計 E の論点）

1. 道具は「build.rs 用ライブラリ（rp1-build）」と「cargo サブコマンド（cargo-rp1）」の 2 つ（案）。
2. ファームもローダーも stable の Rust で作る（案。ローダーは要確認）。
3. 起動一式には、ビルド済みのローダーを入れる（案）。ソースからのビルドは選択式。
4. 利用者の環境ごとの設定（再起動のフック、シリアルポート、TFTP の場所）は `.cargo/rp1.toml`（案）。
