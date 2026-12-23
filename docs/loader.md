# ローダー rp1boot（設計 D、2026-10-23 草案）

BCM2712 の third stage loader。VPU ファームから `kernel=` として起動され、RP1 にファームを載せ、Linux 用の DT を整えて、本来のカーネルへ渡す。

## 0. 今の PoC ローダーから分かったこと（2026-10-23 の記録、2026-10-28 訂正）

| 項目 | 値 | 出典 |
|---|---|---|
| I2C で RP1 へ書き込む時間 | 約 3 秒（62.7 KB のイメージ） | HW 2026-10-23 の UART10 ログ（chip id 15:40:20 → image loaded 15:40:23） |
| ローダー自前の TFTP | **訂正（2026-10-28）**: 旧記録の「initramfs に約 36 秒」は誤帰属。36 秒はカーネル取得完了から initramfs 取得完了までで、間にカーネルの gzip 展開と SHA-256 が入る。initramfs の取得そのものは約 4 秒。再測定: 4.35 MB の取得 2.85 s（約 1.46 MiB/s）、512 B stop-and-wait（STATIC） | 同上（15:39:42 → 15:40:14 開始 → 15:40:18）、2026-10-28 の再測定（HW+STATIC） |
| ローダーの遅さの本当の内訳 | ソフトウェア gzip 展開 約 17.8 s、展開後 Image の検査・SHA-256 約 13.0 s、initramfs の SHA-256 約 2.4 s、I2C 約 3.4 s（64 B チャンク、DIV=2500、実 SCL は未測定）。キャッシュ属性の影響は HYP | 同上 `timing-20261028.json`（HW） |
| TFTP の通信路 | RP1 内蔵の Ethernet（GEM）。RP1 を再ロードすると一度切れる。PoC は「先に全部取る → GEM を止める → RP1 再ロード → GEM を再初期化」 | `net_boot.rs` |
| 配置 | カーネル・initramfs・DTB の置き場所が固定アドレス | `placement.rs` |
| 実験用 feature | 約 50 個。封印（ハッシュ固定）とアドレス直書きが多い | `Cargo.toml` |

## 1. 提案: 大きなファイルは VPU ファームに読ませる

VPU ファームは SD・TFTP（・USB・NVMe）からファイルを読む機能を最初から持っている。TFTP は実測 **約 2.9 MiB/s**（16 MiB 5.48 s、32 MiB 11.02 s、HW 2026-10-28）で、PoC ローダー自前の TFTP（約 1.46 MiB/s）より速い。
ファームの `initramfs` 指定は中身を解釈せずにメモリへ置き、場所を DTB の `/chosen` に書くだけなので、ここに「起動一式の束」を入れる。

**検証済み（HW 2026-10-28、16 MiB と 32 MiB の束）:**

- cpio でない 16 MiB・32 MiB のバイナリをそのまま置き、全域のパターン照合で不一致 0。最大サイズは未確定（**少なくとも 32 MiB**）。
- 置き場所はファームが決める（16 MiB で `[0x2e000000,0x2f000000)`、32 MiB で `[0x2d000000,0x2f000000)`、終端が 0x2f000000 付近）。`followkernel` は「ローダー直後」を意味しない。ローダーは必ず `/chosen/linux,initrd-start/end` を読む。
- `linux,initrd-start/end` は今回 BE32 の 1 セル。4 byte と 8 byte の両方を扱う。
- ローダーは EL2、DTB は 0x20000000 で渡された。
- SD 経路は未試験。

旧 PoC ではソフトウェア展開と SHA-256 が大きな待ち時間だった（§0）。現在はホストで gzip を展開する（§6）。

```
config.txt（生成）
  kernel=rp1boot.img
  initramfs rp1-bundle.img followkernel
  auto_initramfs=0
  arm_64bit=1 ...（固定の行） + --config-extra
cmdline.txt（生成）
  --cmdline の引数 + rp1.bundle=<束の id の先頭 16 桁>（必ず最後）

rp1-bundle.img（生成。cargo rp1 bundle が組み立てる）
  ヘッダー（magic、版、各要素の位置・長さ・SHA-256）
  rp1.elf          … ファーム（.note.rp1、.rp1.dtbo 入り）
  Image           … 本来の Linux カーネル（gzip は束に入れる前に展開）
  initramfs        … 省略可（利用者が指定したファイルを取り込む）
```

これでローダーは SD・TFTP・Ethernet の処理を持たなくてよい。SD 起動とネットブートの違いは VPU ファームが吸収するので、
「SD と TFTP を素直な形で残す」は、ファームの通常の仕組みそのものになる。

**「必ず生成した config.txt / cmdline.txt を使う」の確かめ方**（前案の「ローダーが config.txt を読み直してハッシュ照合」を置き換える）:

| 確かめること | 方法 |
|---|---|
| `kernel=rp1boot.img` が使われた | ローダー自身が動いていること |
| `initramfs rp1-bundle.img` が使われた | `/chosen/linux,initrd-start/end` の先に束のヘッダーがあり、ハッシュが合う |
| 生成した cmdline.txt が使われた | DTB の `/chosen/bootargs` を空白で区切った**引数トークン**の中に `rp1.bundle=<束のハッシュ>` があり、束と一致する。ファームは自分の引数を前に足すので、bootargs 全体の一致では照合しない（HW 2026-10-28: 値はそのまま残る） |
| config.txt の他の行（dtparam、別の overlay）が RP1 の所有物とぶつかっていない | overlay を最後に当てた後の衝突検査（declaration-and-note.md §3.2） |

config.txt の中身そのものは照合しないが、「使われたかどうか」と「結果として衝突していないか」は確かめられる。
config.txt を手で書き換えても、束と cmdline が合っていて衝突が無ければ通る（害が無い変更は許す）。

## 2. 手順

```
VPU ファーム: config.txt / cmdline.txt を処理、rp1-bundle.img を initramfs としてメモリへ、DTB を作る
  → rp1boot（EL2、x0 = DTB）
  1. ログ開始（UART10）。DTB を読む
  2. /chosen の initrd の範囲（1/2 セルどちらも）から束を見つけ、ヘッダーと各要素の SHA-256 を検査する。bootargs のトークン rp1.bundle= と照合する
  3. rp1.elf の .note.rp1 を検査する（CRC、知らない critical レコード、BOOT レコード）
  4. 作業用の DTB に .rp1.dtbo を当てる（rp1_dt::overlay::apply_firmware）。当てた後の衝突を検査する
  5. /chosen の initrd を束の中の initramfs の範囲に書き換える（initramfs が無ければ initrd のプロパティを消す）
     カーネルの置き場所（固定の基準番地 + Image の text_offset）が RAM に収まり、予約やほかの領域と重ならないことを確かめる
  6. RP1: I2C で bootrom に戻す → チップ ID を確かめる → イメージを書き込む → 共有メモリの物理アドレスなどのハンドオフ語を
     共有 SRAM に書く（同じく I2C）→ 起動（EEPROM の bootmain と同じ起動手順）
     （STATIC）I2C3 用の AON GPIO0/1 のプルアップは、ファームウェアから受け取った DTB の AON pinctrl の
     compatible に従い、C0/C1 では +0x18、D0 では +0x14 にだけ設定する。どちらにも一致しなければ AON pinctrl に触れる前に停止する。
     選んだ配置は UART10 に `I2C3 pulls: AON pinctrl +0x14 (D0 layout)` のように出す。チップの stepping とは照合しないので、
     D0 の基板で `bcm2712d0.dtbo` が当たっていなければ C0/C1 と表示して続行する。
     実機で動かしたのは D0 の基板だけ。C0/C1 の経路は D0 の基板では試せないので STATIC のまま。
  7. 確認（旧案、未実装。§6）: ローダーが PCIe を初期化し直し、ファームの準備完了の印を BAR2 で待つ（上限 5 秒）
  8. 非圧縮のカーネルを置く。キャッシュを掃き出し、EL2 のまま x0 = DTB でジャンプ
```

- 手順 6 の I2C 書き込みは約 3 秒かかる（HW）。v0.1 はそのまま受け入れる。短くする案（I2C で小さな stub だけ書き、残りは PCIe の BAR2 経由で書く）は v0.2 で検討。
- 手順 7 は、Linux が起動してから RP1 の不調に気づく（SCMI のクロック待ちで止まる等）のを避けるため。既存 PoC で動いている経路。

## 3. 失敗したとき

公式の EEPROM ブートローダーは、起動方法が失敗すると `BOOT_ORDER` の次の起動方法へ進み、`0xf`（RESTART）なら最初からやり直し、
`0xe`（STOP）ならエラー表示を出して止まる（DOC: Raspberry Pi の BOOT_ORDER の説明。boot.conf のコメントが参照している）。
この CM5 の現在の起動順は `order f1`（NETWORK → SD → RESTART、UART10 の `Boot mode: NETWORK (02) order f1`、HW）。

ローダーの失敗を「この起動方法の失敗」として同じ規則に従わせたいが、**`/chosen/bootloader` に残りの起動順は無い**
（HW 2026-10-28: 全 10 属性 `boot-mode=2`, `version`, `capabilities`, `update-timestamp`, `build-timestamp`, `tryboot`, `rsts`,
`partition`, `arg1`, `count`。BOOT_ORDER 相当は無い）。今の起動方法（`boot-mode`）の種類は分かるが、「次」はローダーが自分では知らない。

**実装している規則（v0.1）**: どの手順で失敗しても、理由を UART10 に `FAIL: <理由>` と出して停止する（WFE で止まり、
再起動しない。例外も ESR/ELR/FAR を出して同じく停止）。HW（2026-10-29、負例 ×1）。次の起動方法へは進まない。
手順 6 以降で止まった場合、再起動しないので RP1 は標準ファームに戻らない（STATIC）。
ACT LED のエラー表示（公式の「長い点滅 n 回 → 短い点滅 m 回」、DOC: Raspberry Pi「LED warning flash codes」）は未実装。

**次の起動方法へ進む（未実装の設計項目）**。満たすべき制約:

- 先へ進めるのは、BOOT_ORDER の中の現在位置と次の値が一意に分かるときだけ。分からないときは停止する。
  普通の再起動では EEPROM が BOOT_ORDER を先頭から辿り直すので、先頭の起動方法で毎回ローダーまで届く構成では同じ失敗を
  繰り返し、末尾に置いた STOP（`0xe`）に届かない。
- `boot-mode` だけでは位置は決まらない。同じ起動方法が BOOT_ORDER に 2 回以上あると、どれが今の試行か区別できない。
  BOOT_ORDER を読めても、`boot-mode` の値が一度だけ現れる場合に限り次の nibble が決まる。
- 次が STOP なら停止する。

候補（どれも未試験）:

- **案 A（DOC/HYP）: 一回限りの起動順で再起動する。** ファームの `set_reboot_order`（config.txt の説明。実行時は mailbox
  property tag `0x0003808b`、4 byte の新しい BOOT_ORDER）。再起動に耐えるレジスタに置かれ、使われたら消える（DOC）。
  EL2 の third stage loader からこの mailbox が使えるかは HYP。
- **案 B（HYP）: EEPROM の BOOT_ORDER を読み、現在位置の次を案 A に渡す。** 読む手段（mailbox で bootloader 設定を読む等）は未確認。
- `boot.on_failure = "stock"`（手順 1〜5 の失敗では overlay を当てずに元の DTB で本来のカーネルを起動する）は案のまま。宣言には無い。

### 3.1 Linux 側の衝突は既定で「無効化して印」、停止は選択（2026-10-30 改訂）

v0.1 は「overlay 適用後の検査で衝突が 1 件でもあれば停止（フォールバック無し）」だった。config.txt の `dtoverlay=` 1 行で
装置が起動しなくなるので、次のように改めた（ユーザー決定 2026-10-30。詳細は declaration-and-note.md §3.2）。

| 場合 | 動作 | UART10 |
|---|---|---|
| Linux の有効なノードが RP1 所有のピン・ブロックを使う（pinctrl、`*-gpios`、hog、rp1_gpio の割り込み、有効に戻された所有ブロック） | そのノードを disabled にして起動を続ける（既定 `linux.on_conflict = "disable"`） | `RP1BOOT_LINUX_DISABLED path=.. label=.. why=..`、`RP1BOOT_LINUX_DISABLED_COUNT=<n>` |
| `/dev/gpiomem0`（`linux.gpiomem = "disable"`、既定） | 無効化（方針。refuse でも行う） | 同上（why に `gpiomem policy`） |
| `linux.on_conflict = "refuse"` で衝突あり | 停止（RP1 も Linux も起動しない） | 理由ごとに `RP1BOOT_LINUX_REFUSED why=..`、`FAIL: .. RP1 not started` |
| 保護ノードに衝突・コンソールが RP1 所有・DT の不備・再検査の失敗 | 停止（方針によらない） | 同上 |

- 停止からの戻し方は config.txt の該当 `dtoverlay=` を外すこと（または宣言を直して作り直す）。停止後に次の起動方法へは進まない（§3）。
- RP1 と無関係な DT の不備（解決できない `stdout-path` の別名、他のコントローラ宛ての壊れた `*-gpios` など）では止めない。
  Linux も無視して起動できるため。コンソールが分からないときに止めるのは、gpiomem 方針以外の無効化候補（衝突）があるときだけ。
  既定の gpiomem 方針では実機の DTB に常に `gpiomem@d0000` の無効化が 1 件あるが、gpiomem は互換と reg で特定でき、コンソールには
  なり得ないので、それだけでは止めない（STATIC、`stock_dtb.rs` の試験）。
- 例外は `pwms` と `dmas`。RP1 が PWM ブロックを持つときは有効な全ノードの `pwms` を、DMA か PIO を持つときは `dmas` を調べる。
  phandle が解決できない、cell の数が合わないなどの不備があれば、他のコントローラ宛てでも停止する（STATIC、`malformed_pwm_dependencies_fail_closed` の試験）。
- HW（2026-10-30、lab ファーム、各 cold boot ×1）: 既定の版で `dtoverlay=uart3-pi5` を足すと serial@3c000（GPIO 8/9 = SPI0 の
  CS/MISO）を無効化して印 2 件（+ gpiomem）、Linux は起動し回帰も合格。`dtoverlay=gpio-led,gpio=22` では leds ノードとその led
  を無効化（印 3 件）。`on_conflict = "refuse"` の版に uart3-pi5 では `RP1BOOT_LINUX_REFUSED` 2 行と `FAIL` で停止し、
  config.txt を戻すだけで同じ版が起動（gpiomem は方針どおり無効化）。

## 4. 部品

| 部品 | 中身 | 出どころ |
|---|---|---|
| `boot/rp1boot`（rp1-hal リポジトリの crate） | lib（ホストで試験）: 束の検査、ELF → イメージ、Image ヘッダー、配置の重なり。bin（aarch64）: 入口・例外、MMU、UART10、RP1 の I2C 起動、Linux への引き渡し | PoC の `rp1_bootstrap.rs` / `bcm2712_i2c.rs` / `bcm2712_aon.rs` / `rp1_image.rs` / `linux.rs` を必要な分だけ移植（**実装 2026-10-29**） |
| BCM2712 の I2C・AON GPIO（RUN ピン）・UART10・タイマー | rp1boot 内の数十行の MMIO（`arch_hal` は使わない）。PCIe RC は触らない（§6） | — |
| DTB の読み書き・overlay の適用・最終検査 | **`rp1-dt`（純 Rust、no_std + alloc）**。libfdt の `fdt_overlay_apply` と同じ意味で、`cargo rp1 check --dtb` と同じコード | 決定（§6）: cc + libfdt はやめた |
| SHA-256 | `sha2`（no_std）。gzip 展開は持たない（カーネルはホストで展開して束に入れる） | — |
| SD・FAT・TFTP・GEM・DHCP | **持たない** | — |

## 5. 決定（2026-10-23）

1. **大きなファイルを VPU ファームに読ませる（束を `initramfs` として渡す）**。ローダーから SD・TFTP・Ethernet の処理が消え、起動も速くなる見込み。
   前に決めた「ローダーが config.txt を読み直してハッシュ照合」は、§1 の確かめ方（束・cmdline のハッシュ・衝突検査）に置き換える。
2. **失敗時は停止する**（§3）。DTB から残りの起動順は読めない（HW）。次の起動方法へ進むのは、BOOT_ORDER 上の位置と次の値が
   一意に分かる手段（案 A・B、未検証）ができてからで、それまでは不明として停止する。
3. **手順 7（PCIe を初期化し直して準備完了を待つ）を既定で有効**にする。
4. **I2C の約 3 秒は v0.1 では受け入れる**。PoC ローダーが遅い原因は 2026-10-28 に調べた（§0）: 主因は TFTP ではなくソフトウェアの gzip 展開と SHA-256。

## 6. v0.1 の実装（2026-10-29、HW）

実装: `boot/rp1boot`（ローダー）、`rp1-dt`（DTB）、`rp1-proto::bundle`（束の形式）、`cargo rp1 bundle`（起動一式）、
`lab/build-rp1boot.sh`（lab の組）。証拠: HW、2026-10-29、cold boot ×2 + 負例 ×1。

| 項目 | 決めたこと | 根拠 |
|---|---|---|
| ツールチェーン | **stable** の Rust、rustup 配布の `aarch64-unknown-none-softfloat` の core/alloc。build-std も nightly 機能も使わない | STATIC（ビルド）+ HW（cold boot で Linux まで） |
| 束 | `RP1BNDL` ヘッダー（各要素の位置・長さ・SHA-256）+ `rp1.elf` + **非圧縮の arm64 Image** [+ initramfs]、4 KiB 境界。束の id はヘッダーの SHA-256、cmdline.txt の末尾に `rp1.bundle=<id の先頭 8 byte の hex>` | ローダーにソフトウェア gzip を持たせない。要素ごとの SHA-256 で壊れた束を拒否（HW: カーネル中の 1 bit 反転を検出） |
| ハッシュ | 束全体（28.7 MB）の SHA-256 を 183 ms（EL2 で恒等写像の MMU・キャッシュを有効にした後） | HW。PoC はキャッシュ無しで Image の SHA-256 に約 13 s |
| overlay | `rp1-dt::overlay::apply`（純 Rust）。fixture と実ボードの DTB で `fdtoverlay` と同じ木になる（ホスト試験）。当てた後に `rp1_dt::check::check`（`gpio-reserved-ranges` の縮小 + `final_conflicts`）。実機では適用と検査で 1 ms | STATIC + HW |
| initrd | `/chosen/linux,initrd-*` を束の中の initramfs の範囲（8 byte）に書き換える。コピーしない | HW（Linux が initramfs から `~ #`） |
| 配置 | ローダー 0x80000（ファームの表示は「offset 0x200000」だが実際は 0x80000 で動く、HW）、カーネル 0x06000000、最終 DTB 0x20200000。ローダー（heap を含む）・カーネル・束・元の DTB・shm・最終 DTB が互いに重なれば停止。`/memreserve/` と有効な `/reserved-memory` の `reg` に重なれば停止するのは、ローダー・カーネル・最終 DTB・束の中の initramfs（STATIC、ホスト試験）。shm の予約は所有検査が見る（declaration-and-note.md §3.2）。束の残りと元の DTB は Linux に渡した後は使わないので、予約とは照合しない | HW |
| RP1 | PoC と同じ I2C 手順。scratch の stack は note ENTRY の初期 MSP（0x10004000、ファームの reset は自分で MSP を設定する）。I2C 27,800 B で 822 ms | HW |
| PCIe（§2 手順 7） | **ローダーは RC を触らない**。VPU ファームは OS 起動前に PERSTn を下げたままにするので、RP1 の冷起動は Linux の brcm-pcie probe の PERSTn 解除（RP1 起動から約 2.5 s）を待ってエンドポイントを立てる（`rp1_hal::cold` の待ちを 1.5 s → 20 s）。手順 7（ローダーでの再初期化と準備完了待ち）は v0.1 では実装しない | HW（perstn_wait 2.4〜2.5 s、link 8.2 ms、SCMI・ドアベル・shm 成立） |
| 失敗時（§3） | v0.1 は理由を UART10 に出して停止（例外も ESR/ELR/FAR を出して停止）。案 A（`set_reboot_order`）・LED は未実装（TODO） | HW（負例） |

実機で分かった注意:

- ファームは **DTB に既にある `/chosen/bootargs` を cmdline.txt の前に足し**、bootargs を約 1966 B で切る（HW）。
  ローダーは末尾のトークンが欠けたら「切り詰め」と出して止まる。`cargo rp1 bundle` は 880 B を超える cmdline を拒否する。
- 基準 DTB: ファームが選ぶ標準の `bcm2712-rpi-cm5l-cm5io.dtb`（+ `bcm2712d0.dtbo`、lab は `dtoverlay=uart1-pi5`）。
  `device_tree=` は使わない。SCMI の transport・クロック利用者の付け替え・予約は `.rp1.dtbo` が自分で足す
  （declaration-and-note.md §3.1）。標準 DTB の `/chosen/bootargs`（約 150 B）がファームにより cmdline.txt の前に付くが、
  880 B の上限内で収まる（HW: bootargs 568 B）。HW（2026-10-29、cold boot 2 回）。
- 旧 PoC の基準 DTB（`scmi_linux.dtb`・`rp1-base.dtb`。`gpio-reserved-ranges` で GPIO 2..53 を予約）は、RP1 所有ピンちょうどを予約する今の方針と衝突する（`check` が予約の縮小として停止する）。標準 DTB を使う。
- 起動時間（電源 → BusyBox の `~ #`、UART の 1 s 精度）: **約 31 s**（PoC 84〜87 s）。内訳: VPU ファーム（束 28.7 MB の
  TFTP 約 10 s を含む）約 26 s、rp1boot 約 1.1 s、Linux 約 3 s。
- SD 起動の経路は未試験。
