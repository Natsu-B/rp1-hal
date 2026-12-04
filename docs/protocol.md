# 通信規約 rp1-proto（設計 C、2026-10-23 草案）

M3（proc0 / proc1）と Linux のユーザープロセスが共有メモリでやり取りする形式。実装は `rp1-proto`（no_std）1 つで、
M3 側（`rp1-link`）と Linux 側（`rp1-linux`）の両方がそれを使う。ホストで単体試験できる形にする。

前提:

- STATIC: `ring` と `block`、双方向の `channel` と要求・応答の `rpc`。双方向の端点は 2 本の ring を使う。
- PCIe の書き込みは posted で速く、読み出しは往復が要って遅い。どちらの側も「相手のメモリには書くだけ、読むのは自分の手元」にする。
- Linux カーネルは 16 KiB ページ（`6.12.75-v8-16k`）。UIO の mmap は 16 KiB 境界・16 KiB 単位。64 KiB ページのカーネルも将来ありうるので、
  DDR 側の領域は 64 KiB 境界にそろえる。

## 1. メモリの配置

### 1.1 2 つの場所

| 場所 | 大きさ | M3 から | Linux から | 置くもの |
|---|---|---|---|---|
| **link ページ**（共有 SRAM の 1 ページ） | 16 KiB（`0x2000_c000..0x2001_0000`、末尾 `0xff00..` の予約を除く） | ローカル（速い） | BAR2 経由。書き込みは posted、読み出しは遅い | Linux → RP1 リングの本体と head、RP1 → Linux リングの tail、通知の待ちフラグ |
| **DDR 領域**（BCM2712 の DDR、reserved-memory） | 領域は 64 KiB 単位、予約全体は 1 MiB 単位（1..16 MiB） | outbound 窓（0x8100_0000..）。書き込みは posted、読み出しは遅い | ローカル（uncached） | 領域ヘッダー、RP1 → Linux リングの本体と head、Linux → RP1 リングの tail、`block` |

- 配置は宣言で選べる（`placement`、§1.3）。v0.1 が実装するのは `reader-local`（既定）だけ。
- link ページは BAR2 の 16 KiB 1 枚を UIO（名前 `rp1:link`）で見せる。リングごとに別ページにはできない（共有 SRAM は 4 ページしかない）ので、
  link ページは全リングで共用する。ファームのイメージは残り 48 KiB（`0x2000_0000..0x2000_c000`）に収める。
- DDR 領域は `shm` ごとに UIO（名前 `rp1:<name>`）を分ける（権限を分けられる）。

### 1.1.1 link ページの先頭（`rp1_proto::link`、`rp1_proto::status`）

| オフセット | 内容 | 書く側 |
|---|---|---|
| 0x00〜0x23 | 固定語: ハンドオフ（0x00〜0x0c）、予約（0x10 / 0x14）、`SHM_GENERATION` / `SHM_STATUS` / `SHM_REQUEST`（0x18 / 0x1c / 0x20） | ローダー / Linux / proc0 |
| 0x24〜0x3f | lab と診断用（lab のファームとスクリプトが 0x24 / 0x28 / 0x2c を使う）。ライブラリは使わない | lab |
| 0x40〜0xbf | ファームの状態語（§9） | rp1-rt |
| 0xc0〜0xff | NOTE v3 の link wake mailbox（§10）。v2 では宣言領域に割り当て可 | §10 |
| 0x100〜 | 宣言した領域の SRAM 部分（v2 は 0xc0 から、v3 は 0x100 から） | 端点 |
| 0x17c0〜0x18bf | SCMI shmem | Linux / proc0 |

0x00〜0x3f は凍結する。新しい語は足さない。

### 1.2 配置の選択（`placement`）

| 値 | 内容 | link ページ | v0.1 |
|---|---|---|---|
| `reader-local`（既定） | 制御語とスロットを「読む側の手元」に置く（§2.2）。どちらも相手側へは書くだけ | 使う | 実装する |
| `linux` | リングを両方向とも Linux の DDR に置く。RP1 は DDR を読む（遅い）が、共有 SRAM を使わない | 使わない | 宣言・note の値だけ予約（選ぶとビルドエラー「未実装」） |

- 宣言: `[package.metadata.rp1] link_page = "16KiB"`（既定）か `"none"`。`"none"` のときは全リングが `placement = "linux"` でなければならない。
- note の SHM_REGION に `placement` を持たせ、critical 扱いにする（知らない配置の note は読み手が拒否する）。
- 将来 `linux` を実装しても、`rp1-linux` / `rp1-link` の公開 API（`RingTx` / `RingRx`）は変えない。違いは配置と内部の手順だけ。

### 1.3 DDR 領域の先頭（領域ヘッダー、64 バイト、DDR 領域全体で 1 つ）

| オフセット | 型 | 内容 | 書く側 |
|---|---|---|---|
| 0 | `[u8; 8]` | `"RP1SHM\0\0"` | RP1 |
| 8 | `u16` | 規約の版 = 1 | RP1 |
| 10 | `u16` | ヘッダー長 = 64 | RP1 |
| 12 | `u32` | 世代番号（§4）。奇数 = 初期化中、偶数 = 使用可 | RP1 |
| 16 | `[u8; 32]` | note の SHA-256（Linux 側が自分の読んだ note と照合） | RP1 |
| 48 | `u32` | 領域数 | RP1 |
| 52 | `u32` | RP1 の起動からの経過（µs、生存確認用。任意） | RP1 |
| 56 | `u64` | 予約 0 | — |

各 `shm` の位置（DDR・link ページ内のオフセット）は note の SHM_REGION にあるので、ヘッダーには目録を置かない。

## 2. ring

1 書き手 1 読み手、固定長スロット、深さは 2 の冪。添字は 32 bit で単調増加（`index & (depth - 1)` がスロット番号）。

### 2.1 スロット

```
u32 seq     書き手が付ける通し番号（= 書き込み時の head）。読み手は期待値と比べ、ずれたら Error::Corrupt
u16 len     payload の長さ（T のサイズ以下）
u16 flags   bit0 = overwrite 書き込み中、他は予約 0
T   payload 8 バイト境界に 0 埋め
```

スロット長 = `8 + round_up(size_of::<T>(), 8)`。

### 2.2 制御語（それぞれ 1 語。偽共有を避けるため 64 バイトずつ離す）

| 語 | 書く側 | 置き場所 |
|---|---|---|
| `head` | 書き手（次に書くスロットの添字） | 読み手の手元 |
| `tail` | 読み手（次に読むスロットの添字） | 書き手の手元 |
| `waiting` | 読み手（眠りカウンタ。眠る前と起きた後に 1 ずつ足す。奇数 = 眠っている） | 書き手の手元 |
| `dropped` | 書き手（満杯で捨てた数） | 読み手の手元（観測用） |
| `head_hi`（`head` の +4） | 書き手（`overwrite` のみ。`head` が `u32::MAX` から 0 へ回った回数） | 読み手の手元 |
| `tail_hi`（`tail` の +4） | 読み手（`overwrite` のみ。`tail` が回った回数） | 書き手の手元 |

| 向き | スロットと `head`・`dropped` | `tail`・`waiting` |
|---|---|---|
| RP1 → Linux | DDR 領域 | link ページ |
| Linux → RP1 | link ページ（小さい。宣言の深さ × スロット長が link ページの予算に入ること） | DDR 領域 |

### 2.3 手順

満杯時の動きはリングごとに宣言で選ぶ（`overflow`）:

| 値 | 満杯のとき | 使いどころ |
|---|---|---|
| `reject`（既定） | 書き手は `Err(Full)` を返し、`dropped += 1`。データは失われない（書き手が捨てる判断をする） | コマンド、取りこぼせないデータ |
| `overwrite` | 書き手は最古のスロットを上書きして進む（FreeRTOS の上書き送信と同じ考え方）。読み手は追い越されたことを検出して `Lost(n)` を返し、最新側へ追従する | 計測値のストリームなど「最新が大事」なもの |

書き手（`push`、`reject`）:

1. `tail`（手元）を読み、`head - tail == depth` なら満杯 → `Err(Full)`（`dropped += 1` は手元だけで数え、次に成功した push で相手側へ書く。満杯で回し続ける書き手が相手のメモリへ書き込みを浴びせないため）。
   実装は前回読んだ `tail` を手元に持ち、それで空きが足りないときだけ読み直す（`tail` は増えるだけなので、古い値は空きを少なく見積もるだけ）。
2. スロット `head` に `seq`・payload を書く。`reject` の `len` は書き手の `attach` が全スロットに一度だけ書く（値は変わらないので、未読スロットに同じ値を書き直しても読み手に影響しない）。M3 → DDR の posted 書き込みは 1 語 約 0.54 µs（HW, 2026-10-29）なので 1 件あたり 1 語減らす。
3. 書き込みの完了を確定する（M3: `dsb`。Linux: Device 属性の書き込みは発行順に出る）。
4. `head += 1` を書く。
5. 通知を使うときだけ（`notify = "irq"`）: `head` を同じ窓から読み戻して到達を確定し（`RingTx::wake_needed`）、その後 `waiting`（手元）が奇数で、まだ通知していない値なら通知し、その値を覚える（§3.1）。1 回の眠りに通知は 1 回まで。追いついている読み手（偶数）には通知しない。バッチ（`push_slice`）なら 1 回に 1 度呼べば足りる。Linux → RP1 では記憶を持たず、奇数なら毎回鳴らす（`RingTx::reader_asleep`、§3.2）。

読み手（`pop`）:

1. `head`（手元）を読む。`tail == head` なら空 → `None`。実装は前回読んだ `head` を持ち、それで空に見えるときだけ読み直す（読み直した後に barrier）。
2. barrier 後にスロット `tail` を読み、`seq == tail` と長さを確かめ、payload を普通のメモリへコピーする。
3. barrier 後に `tail += 1` を相手側へ書く（posted）。

まとめて送る・受け取る（`push_slice` / `pop_into`、`reject`）: 手順 2 を複数スロットについて行ってから、barrier と `head`（または `tail`）の公開を 1 回だけ行う。
相手からは一度に n 件が見える。`push_slice` は書けた件数を返し、足りない分は `dropped` に数えない（呼び手がまだ持っている）。
`pop_into` は途中のスロットの検査に失敗したら、それまでの件数を返し、次の呼び出しで誤りを返す。`overwrite` のリングでは `pop_into` は 1 件ずつ（`Lost(n)` を失わないため）。

`overwrite` のときの違い:

- STATIC: 書き手は `tail` を見ず、flags bit0 を立てて barrier → payload と `seq=head` → barrier → flags を 0 → barrier → head を公開する。
  `u32::MAX` も有効な連番なので、書き込み中の印には使わない。
- 読み手は `head-tail > depth` なら `Lost(head-tail-depth)` とともに `tail=head-depth` へ進む。
  `head`・`tail` は上位語（`head_hi`・`tail_hi`）と合わせた 64 bit で比べる。書き手は止まった読み手に制限されないので、
  32 bit だけでは読み手の停止中に `2^32` 件進むと `head == tail` になり、残っているスロットも `Lost` も見えなくなる（レビュー 2 #4）。
  書き手は `head` が 0 に回ったとき、`head` の後に barrier を挟んで `head_hi` を書く。読み手は `head_hi` → barrier → `head` の順に読むので、
  新しい `head_hi` を見たなら `head` も新しい。ずれ得るのは「`head` だけ新しい」場合で、そのとき差は負になり、空（古い `head` と同じ扱い）とみなす。
  `Lost` の件数が `u32::MAX` を超える場合は分けて返す（合計は正確）。`reject` は書き手が `tail` で止まるので上位語を使わない（常に 0）。
  スロットの flags と seq を barrier を挟んでコピーの前後に読み、flags=0・seq=tail が両方一致した場合だけ返す。
  競合が続いたら `NotReady` を返し、呼び手が再試行する。
  STATIC: 1 回の読み出しで `head` を読む間、または payload をコピーする間に書き手が `2^32` 件進んで一巡しても、読み手は検出できない。
  `tail` が `2^32` 件の境界をまたぎ、`tail` を公開した後に `tail_hi` を公開する前に読み手が終了すると、再 attach 時に誤って `Lost` を返すことがある。
- `tail` と `waiting` は通知の間引きのためにだけ使う。

眠る（`wait`、`notify = "irq"` の RP1 → Linux のリング）:

1. 空でなければ眠らない。
2. `waiting` を次の奇数にして相手側へ書き、**同じ窓から読み戻して**到達を確定する（posted 書き込みは `dsb` だけでは相手のメモリに届いた保証がない）。
3. **もう一度 `head` を読み**、空でなければ `waiting` を偶数に戻して戻る（通知の取りこぼし防止）。
   書き手側の 5. と対になり、両方が「自分の書き込みの到達を確定してから相手の値を読む」ので、両者が古い値を見て眠り続ける組み合わせは起きない（STATIC/DOC: PCIe の非 posted 読み出しは同じ経路の先行 posted 書き込みを追い越さない）。
   - 書き手が `waiting` を古い（偶数の）値で読んだなら、その読み出しは書き手の `head` の到達より後なので、読み手の 3. の再読は新しい `head` を見る。
   - 読み手の 3. が古い `head` を見たなら、読み手の 2. の到達はその前なので、書き手の 5. は奇数を見て通知する。
4. 通知を上限付きで待つ（Linux: `rp1:irq` UIO の `poll`、1 回 10 ms まで）。戻ったら `waiting` を偶数にし、1. へ（起床は合図。§3）。
   書き手が 1 件ずつ速く書く場合は、arm の前に短くポーリングする（`RingRx::set_spin`）と、取り消される arm とその通知が減る。

- 値を数で持つ理由: 0/1 の旗では、書き手は「通知済みの眠り」と「新しい眠り」を区別できず、眠っている間ずっと push のたびに通知するか、
  通知を 1 回に絞ると、読み手が起きて（0）すぐまた眠った（1）ときに書き手が 0 を見逃して次の眠りを通知しない。数なら続く眠りの値は違う。
- 一巡: 書き手が覚えるのは最後に通知した値だけ。通知のないまま 2^31 回眠ると、その値が再び現れ、その眠りは通知されない
  （10 ms ごとの再確認だけなら約 248 日）。データは読み手の上限付き再確認で拾う（遅れは最大 10 ms）。通知が合図にすぎない理由の一つ。
- 再起動: 読み手の attach は `waiting` を読み、奇数（前の読み手が眠ったまま終わった）なら偶数へ進める。書き手の attach は「通知済み」を
  持たない状態から始めるので、眠っている読み手には次の呼び出しで通知する。
- 再確認で取り消した眠り（3. で空でなかった）の奇数値を書き手がその前に読んでいれば、通知は出る。その起床は後で空振りになる（許容）。
- 代償: 通知を使う push（またはバッチ）ごとに PCIe の読み出し往復 1 回（`head` の読み戻し）。この読み戻しで posted 書き込みも完了する。
- HW（2026-11-05、cold boot 3 回）: 10^6 件で欠落・破損・見直しでの拾い 0。数値は design.md §6.2。

### 2.4 順序の根拠と未確認点

- RP1 → Linux: M3 の posted 書き込み（スロット → head）は同じ outbound 窓を順に通る。PCIe は posted 書き込みの順序を保つ（DOC）。
  ただし通知（MSI-X など別経路）が書き込みより先に着く恐れがあるので、通知の前に同じ窓へ 1 回読み出しをして到達を確定する
  （既存の SHM 契約: payload → barrier → 同じ窓の読み出し → barrier → 通知、HW 実績あり）。
- Linux → RP1: Linux の BAR2 への書き込みは Device 属性で発行順。M3 はローカル SRAM を読む。
- 未確認（TODO）: M3 の outbound 窓が Normal 属性の領域（0x8000_0000..）にあることで、M3 側の書き込みが並べ替えられないか。

### 名前付き channel と RPC（STATIC）

`<name>-dn` は Linux → RP1、`<name>-up` は RP1 → Linux。どちらも `reader-local` と
`reject` を使う。Linux は up、dn の順に UIO をロックする。channel は両端点を `split` できる。

IRQ の名前付き channel では、Linux が応答の `tail` を公開してから既存のドアベルを鳴らす。
成功した読み取り 1 回（バッチなら 1 バッチ）につき BAR1 への posted 書き込み 1 回で、空読みと RPC では鳴らさない。
再 open 時にも 1 回通知し、`tail` の公開直後に前の読み手が終了した場合を扱う。
`Channel::respond` は返答の空きを処理予算にして、満杯なら要求を消費せず `Idle` を返す。
両リングが IRQ の場合は、この通知で処理を再開できる。旧クライアントにはこの通知がないため、
`lab/ping-firmware` の legacy 像は既存の 1 秒の心拍でもイベントを送る。応答待ち専用のアラームは使わない。

RPC は同じ深さの 2 本を使う。ファームの `Server::serve` は要求順に 1 件ずつ応答する。
応答の publish に失敗したら drain を止め、以後 `Reset` を返す。Linux の `Client::call` は
送信時の `dn.head` と受信時の `up.tail` を比較する。未回収数 `dn.head.wrapping_sub(up.tail)`
を深さ以下に抑えるので、処理中の要求にも応答の空きがある。再 open では共有の添字を読む。

正の timeout は送信と受信に共通の締切。ゼロなら空きがあるとき 1 件送って `Timeout` を返す。
後続の call は期限切れの応答を回収して捨てる。未回収数が深さに達したら `Busy`。期限切れの要求も
処理されることがあるため、自動で再送しない。停止・panic・fault を観測すると `PeerDown` を返す。

## 3. 通知

| 向き | 方法 | 実測 |
|---|---|---|
| Linux → RP1 | BAR1 の `PROCn_INTF` force → 読み手の `IO_BANK0`（`Doorbell<PIN, CORE>`、§3.2） | HW（2026-11-26、cold boot 1 回） |
| Linux → proc0 | mailbox（SYSCFG PROC_EVENTS）。ch0 は SCMI が使うので ch1 以降。端点の通知には使わない | 配送は HW。遅延は未測定 |
| RP1 → Linux | `host_irq = true` のコア（1 つだけ）が MSI-X vector 29（TIMER アラーム 3）の TEST をパルス → `rp1:irq` UIO の IRQ（`rp1_link::notify::HostIrq`、design.md §6.2）。hwirq58 は rp1-mailbox/SCMI が専有したまま | design.md §6.2（往復 p50 約 8.6 µs、HW 2026-11-05） |
| どちらでも | 通知なし（`notify = "poll"`）。受け手がポーリング | — |

宣言は ring ごとに `notify = "irq"`。rp1-to-linux なら宣言した core が `host_irq = true` を、linux-to-rp1 なら `doorbell` を持つこと
（rp1-build が検査）。RP1 の端点は通知手段を大きさ 0 の型引数（`Poll` / `HostIrq` / `Doorbell<PIN, CORE>`）で持つ。
Linux の端点は note に従い `rp1:irq` または `rp1:doorbell` を共有で開く。

### 3.1 RP1 → Linux

- RP1 の `rp1_link::RingTx::send` / `send_slice` / `flush`（と `send_*_dma`、dma.md）は公開の後に §2.3 の書き手 5. を行い、
  未通知の眠りがあればパルスする。`push` / `push_slice` / `push_with` は鳴らさない（まとめた後に `flush`）。
- Linux の `rp1_linux::RingRx::recv(timeout)` / `recv_into(out, timeout)` / `wait(timeout)` は §2.3 の「眠る」を行う。
  1 つの `RingRx` の待ちは自分の ring だけを arm する。複数を 1 スレッドで待つときは
  `Firmware::wait_any` が全 ring を arm して再確認し、空なら 1 回眠る。
  `rp1:irq` は共有で開くので、別々のプロセスが別々のリングを同時に待てる（HW 2026-11-26、`events0` と `tick0` の 2 プロセス）。
- 割り込みは合図であってメッセージではない。
  - 公開してから通知する。端点の `send*` / `flush` は `head` を同じ窓から読み戻してからパルスする。端点を通らないデータは
    `HostIrq::pulse_after_sram_write`（barrier → パルス）で知らせる。barrier だけで足りるのは RP1 の SRAM（link ページ、共有 SRAM
    上の領域）にあるデータだけで、Linux DDR にあるなら先に `rp1_link::flush_window`（同じ窓の読み戻し）で posted 書き込みを
    完了させる。barrier は PCIe の posted 書き込みの到着を待たないので、DDR のデータより先に Linux が起きて古い値を読みうる（STATIC）。
  - 失う・まとまる: Linux が vector を有効にする前（最初の `write(1)` の前）のパルスは消える。起床から次の `write(1)` までの
    パルスは 1 回にまとまる（lazy disable）。vector 29 の本来の割り込み源（TIMER アラーム 3、`host_irq` が所有し誰も
    立てない）が立っている間のパルスはエッジにならず届かない（design.md §6.2）。
  - よって受け手は、起床のたびと、起床が無くても上限付きの待ち時間（10 ms）ごとに、待っているデータを見直す。
    1 回のエッジを無期限に待たない。起床してもデータが無いこと（空振り）も許す。この向きは通知が失われても遅れるだけで止まらない。
- UIO の IRQ（`uio_pdrv_genirq`）は割り込みのたびに無効化されるので、`read` の後に `write(1)` で再度有効にする（rp1-linux が行う）。
- Raspberry Pi OS（2026-04-21 版）の bcm2712 系 DTB 8 個と overlay 363 個を調べた範囲では、
  RP1 の MSI-X vector 26〜29 に利用者は無い（STATIC、2026-11-26）。overlay 6 個にあった 26・27 は
  `interrupt-parent = <&gpio>` の GPIO 番号。

### 3.2 Linux → RP1

Linux は note の LINK からピンとコアを取り、`rp1:doorbell`（BAR1 の IO_BANK0、16 KiB）の
`PROCn_INTF` の SET 別名（`0x2108 + 0xc·n`）へ `1 << pin` を書く。端点ごとの UIO は
`flock` で排他にする（2 つ目は `Err(Busy)`）。

```
Linux writer (send / send_slice; at open from W3)    RP1 reader (IO_BANK0 handler)
  W1 store slots         (BAR2)                        R0 store INTF CLR                  doorbell.ack(), once
  W2 barrier; store head (BAR2)                        R1 store waiting = even            (outbound window)
  W3 barrier; load head  (BAR2); barrier               R2 pop: load head (SRAM); barrier; load slot;
  W4 load waiting        (DDR, local)                         barrier; store tail (window)   ... up to max
  W5 if odd: store INTF SET (BAR1)                     R3 store waiting = next odd        (outbound window)
                                                       R4 barrier; load waiting (window); barrier
                                                       R5 load head (SRAM); if not empty disarm and goto R2
```

- 書き手（`rp1_linux::RingTx`）: `send` は push の後に、`send_slice` は 1 件以上書けたときに W3〜W5 を 1 回行う
  （`rp1_proto::shm::RingTx::reader_asleep`）。RP1 → Linux と違い、通知済みの記憶を持たず、奇数なら毎回鳴らす。force はレベルなので、
  立っている間の再通知は同じ force にまとまる。通知済みの値を覚えないので、カウンタが一巡しても通知できる。
  費用は 1 件（またはバッチ）ごとに BAR2 の読み戻し 1 回と、読み手が眠っていれば BAR1 への posted 書き込み 1 回。
- `Firmware::ring_tx` は IRQ 端点を開くと W3〜W5 を 1 回行う。前の書き手が公開と通知の間で終了しても、
  次の書き手が送信せずに読み手を起こせる。
- RP1 の `link.open(&mut irq.IO_BANK0)` は Ready まで WFE で待ち、生成ハンドラでドアベルを ack して
  スレッドを起こす。全端点が `Idle` のときに WFE へ戻る。`try_open` は R3〜R5 を行う。
  空なら arm したまま返し、データがあれば arm を解除してドアベルを立てる。
  端点をハンドラで処理する場合は、次のように明示的に制御する。

  ```rust
  // IO_BANK0 handler body; `doorbell`, `down_a` and `down_b` come from the handler's statics.
  doorbell.ack(); // R0: once, before every ring that shares this doorbell
  let more = [down_a.drain(16, handle_a), down_b.drain(16, handle_b)];
  if more.contains(&Ok(Progress::More)) {
      doorbell.raise(); // a budget ran out and that ring is not armed: run the handler again
  }
  ```

  `ack` を ring ごとに行うと、先に arm した ring への通知を次の `ack` が消しうる。
  `drain` は最大 `max` 件（0 は 1 件）を処理し、空で arm できれば `Idle`、予算を使い切れば arm せず `More` を返す。
  `More` なら書き手の通知を待たずに `raise()` するか、もう一度 drain する。
- 端点をハンドラへ渡してから `doorbell.raise()` を 1 回呼ぶ（またはその後で `IO_BANK0` の線を有効にする）。
  渡す前にハンドラが入ると、端点を処理せず `ack` する。開いた時点でデータがあった ring は arm していないため、そのまま止まる。
- RP1 の端点は窓へ触る前に手元の `SHM_STATUS` を読み、Ready でなければ `Err(Reset)` を返す（STATIC）。
  proc0 では判定の後に PERSTn が入る余地がある（`flush_window` と同じ）。

前提。**以下の議論はこの 4 つが成り立つ場合に限る。**

| # | 前提 | 分かっていること |
|---|---|---|
| P1 | 窓を通る読み出しは、同じ側が同じ窓へ先に出した書き込みが相手のメモリに届いてから戻る。(a) RP1 の outbound 窓 → DDR、(b) Linux の BAR2 → SRAM | PCIe のリンク上の順序規則は DOC。RP1 内部（AXI ↔ PCIe ブリッジ）と RC 側の経路は HYP。HW（2026-11-26）: (b) と (a) の両方を使う `DOWNIRQ` 10^6 件で停止 0。読み戻しを外した対照（lab の `controls`、記録のみ）も停止 0 で、反例が出ていないだけ |
| P2 | Linux の UIO mapping は Device 属性で、store は書いた順に 1 つずつ出る | STATIC: `uio_mmap_physical` が `pgprot_noncached`、arm64 では `MT_DEVICE_nGnRnE`（6.12 のソース）。Raspberry Pi のカーネルで同じかは未確認 |
| P3 | M3 は barrier をはさんだ store → load を書いた順に実行し、outbound 窓（M3 から見て Normal 属性の領域）でも入れ替わらない | HYP（§2.4 の未確認点。RP1 → Linux も同じ前提） |
| P4 | `PROCn_INTF` の force は CLR 別名に書くまで残る（レベル） | HW（GPIO27 / GPIO26 のドアベル、2026-11-26 の `DOWNIRQ` / `DOWN0IRQ` と自己試験 `IRQ_P0_DBELL` / `IRQ_P1_DBELL`） |

ホストの模型（`rp1-proto` の `shm::tests::notify`、STATIC）は P1 を仮定して、書き手 2 つ・ドアベル 1 本・読み手 1 つの全スケジュールを
プリエンプション数の上限つきで調べる。`ack` を ring ごとにする・`More` を捨てる・開いた直後の通知を外す・どちらかの読み戻し
（W3 または R4）を外す、のどれでも停止するスケジュールが見つかり、手順どおりなら見つからない。模型が示すのは「P1 の下で
手順に抜けが無い」ことだけ。

W3 と R4 の読み戻しにより、W4 が arm を見逃したときは R5 が公開済みの `head` を見る。
逆に R5 が新しい `head` を見逃したときは W4 が arm を見て鳴らす。R0 で消した通知の `head` はすでに
SRAM にあり、その後の drain が読む。R0 より後の force は次の `ack` まで残る。

RP1 の読み手に時間での再確認は無い。ドアベルを取りこぼすと ring が止まりうるため、lab はメッセージが
残ったまま `tail` が 1 s 動かなければ `<NAME>_STALL` で不合格にする。

| 確認項目 | 強さ |
|---|---|
| `down1` 10^6 件、予算 1・バースト 128 での `More`、proc0 / GPIO26 の `down0` 10^4 件、書き手 50 回の強制終了後の送受信 | HW（2026-11-26、cold boot 1 回、欠落・破損・停止 0） |
| 1 本のドアベルで 2 ring を drain、送信せずに開く場合の通知 | STATIC（ホスト試験と模型）。`DOWNIRQ_REOPEN` は実機未確認 |

## 4. Legacy の世代番号（NOTE v2）

1. 生成された `rp1::link::try_enable` で RP1 は世代番号を奇数にし、DDR 領域と link ページの割当範囲をゼロ化し、ヘッダーを書き、偶数（前の値 + 2）にする（STATIC）。
2. Linux の `Firmware::open_legacy` はローダーの引き継ぎを note と照合する。`wait_ready` が SHM を要求し、
   IRQ リングがあればそのドアベルでも要求を通知する。proc0 の `link::enable` はそのイベントで起きる。
   旧クライアント向けに起動中だけ 10 ms のアラームを併用する。Linux はヘッダーの偶数の世代番号と
   note の SHA-256 を検査してから端点を開けるようにする。
3. Linux 側は読み取りの前後、書き込みの前に世代番号を見て、変わっていたら `Err(Reset)` を返す。書き込み済みのデータを取り消すことはできない。cold boot 以外の同時リセットからの回復は保証しない。
4. Linux のプロセスが再起動しても、`tail` は共有メモリに残っているので続きから読める。最初から読み直す `reset` は v0.1 では持たない。
5. v0.1 は cold boot のみ（PCIe リセットで outbound ATU が消える）。RP1 の再ロードは Linux の再起動を伴う。

## 5. block

```
offset 0   u32 seq       SeqLock（writer = rp1 か linux のとき）。奇数 = 書き込み中
offset 4   u32 flags     予約 0
offset 8.. T             8 バイト境界
```

| writer | 同期 | 書く手順 | 読む手順 |
|---|---|---|---|
| `rp1` / `linux` | SeqLock | seq を奇数に → T を書く → seq を偶数に（すべて posted、同じ経路なので順序が保たれる） | seq を読む → T をコピー → seq を読む。奇数か変化していたらやり直し |
| `both` | 利用者に任せる | `raw()` で生の読み書き API だけを渡す | 同左 |

- RP1 が `block` を読むのは PCIe の往復になり遅い（「遅くて大きいメモリ」）。大きなデータは RP1 が書き、Linux が読む向きを推奨する。
- Linux 側は uncached（Device 属性）で mmap するので、`rp1-linux` は整列した volatile u32/u64 アクセスだけを使い、生の `&[u8]` を渡さない。

### 5.1 latest（模型だけ。配線なし、wire 未凍結）

書き手 1 つの「最新の値」。面が 2 つと公開語 1 つで、書き手は待たない。`rp1_proto::shm::LatestTx` / `LatestRx`（feature `unstable-latest`）とホスト模型だけがあり、
宣言・NOTE・`rp1-link`・`rp1-linux` からはまだ使えない。配置は変わりうる。

STATIC: 並行する書き手と読み手は別々のプログラムとして外部プロセッサ間で動き、Rust の割り当て外にある I/O mapping を使う。
同じ Rust プログラム内では、通常 RAM と I/O mapping のいずれでも競合するアクセスを並行させない。
`seq` の整列した 32 bit アクセスは相手側からも不可分であること、窓と barrier が面の書き込み → 公開 → 面の再利用の順を保つことが条件。
再利用中の面を読むことはありうる。全ビット列が有効な `Message` のコピーを作り、再利用より前の公開を 2 回目の `seq` 読み取りで検出して捨てる。
同じ `seq` への一周は 1 秒の制限で除く。これらの条件の下で確かめるのは外部 peer とのプロトコルであり、通常 RAM の並行 volatile アクセスの同期には使えない。

```
region  +0x00 u32 seq       公開語。0 = まだ無い、全 1 = 線が落ちている（書かない）。face = seq & 1
        +0x04 u32[3]        予約 0
        +0x10 face[0]       stride = align_up(16 + size_of::<T>(), 8)
        +0x10+stride face[1]
face    +0x00 u64 stamp     採取時刻（RP1 タイマー µs、0 = 不明）
        +0x08 u32 generation  書き手が attach した session の SHM_GENERATION。毎回の公開で書く
        +0x0c u32 arm       計算時の lease の世代（0 = lease なし）
        +0x10 T             stride まで 0（領域は最初に 0 で、埋め草に 0 以外を書く者はいない）
next(seq) = seq == 0xffff_fffe ? 1 : seq + 1
size = 16 + 2 * stride      size_of::<T>() は 1..=1024
```

| 段 | 書き手 | 読み手 |
|---|---|---|
| 1 | `n = next(手元の seq)`。`attach` の時だけ mapping の `seq` を読む（non-posted 読みは死んだ前任の posted 書き込みを追い越さない、という PCIe の順序規則による。実機では未確認） | `t0`、`s1 = seq`。0 なら値なし、全 1 なら `Down` |
| 2 | 面 `n & 1` を整列した volatile 語で書く | barrier |
| 3 | barrier | 面 `s1 & 1` を整列した volatile 語で写す |
| 4 | `seq = n` | barrier、`s2 = seq`、`t1` |
| 5 | barrier（次の公開の段 2 は必ずこの後） | `s1 == s2` かつ `t1 - t0 <= 1 s` の時だけ採用。違えば 2 回まで読み直し、駄目なら `Busy`（値は返さない） |

- 同じ `seq` に戻るまで 2^32 − 2 回の公開が要る。公開が毎回リンクを渡る配置（Linux が RP1 の SRAM に書く、RP1 が Linux の DDR に書く）
  では、1 回 24 B 以上を PCIe 2.0 x4（片方向 2 GB/s）に流すので 51 s 以上（計算、実測ではない）。RP1 → Linux は M3 の store
  速度で決まり、これより遅い（HYP、未実測）。Linux が自分の DDR に書き RP1 が読む配置では、公開はリンクを通らないので
  この下限は使えない。その配置を配線するには、書き手の最大公開速度から一周の下限を示す（1 s の採用条件はそれに依存する）
  か、配置を契約から外す（未決の設計項目。今は配線なし）。時刻は 64 bit で、読み手が止まっている間（SIGSTOP、suspend）も進む物を使う
  （Linux は `CLOCK_BOOTTIME`。`CLOCK_MONOTONIC` は suspend を数えない。32 bit の µs は 71.6 分で回る）。時計は引数なので、この条件は配線する側の試験で確かめる。
- データの公開だけなら読み戻さない。別経路の通知を足すなら、通知の前に同じ窓から読み戻す。
- `age_max` は「この `seq` を見なかった最後の成功読み取りの開始」から読み終わりまで。`attach` の時に既に値があれば、次の値を見るまで不明（`None`）。
- 読み手が最大 3 試行を連続して実行でき、1 試行全体が 1 秒以内で、公開の間隔が最長の試行時間の 4 倍以上なら、公開によって全試行が棄却されることはない。
  試行中や試行間に読み手が長く止まる場合、`Busy` がありうる。RP1 の読みは `6 + ceil(size / 4)` 回の load（4 B で 7 回、256 B で 70 回、1024 B で 262 回）。
  DDR に置くと 1 回 1.32 µs（design.md の実測）の往復なので、256 B で約 92 µs、1024 B で約 346 µs（計算）。1 kHz のループで読む型は 256 B 以下を目安にする（仮置き、未実測）。
- STATIC（ホスト模型）: 1 回の読みと 2 回の公開の全スケジュールで、混ざった値・古い値を返さない。barrier の間の store は、64 bit の語のままでは
  全順序、32 bit の半分ずつでは順と逆順で着かせた。load 1 回は分割されないと仮定している。実機の窓での不可分性、順序（P3、HYP）と速度は確かめていない。

## 6. 型

- payload の型は `#[derive(rp1_proto::Message)]`: `#[repr(C)]`、パディング無し、どのビット列も有効（`bool` や参照、`enum` の不正値を持たない）。
  enum は `#[repr(u32)]` の C 風だけを許し、受信時に検査して不正値は `Error::Invalid`。
- 型 ID（64 bit）は型名・サイズ・各フィールドのオフセットと型から derive が計算し、note に入る。Linux 側の `open::<T>` は型 ID が一致しなければ失敗する。
- エンディアンは両側リトルエンディアン（固定）。

## 7. エラー

| エラー | 意味 |
|---|---|
| `Full` | 書き手: リングが満杯（`overflow = "reject"`。捨てた数は `dropped`） |
| `Lost(n)` | 読み手: `overflow = "overwrite"` で n 件追い越された（エラーではなく通知。続けて読める） |
| `Corrupt` | 読み手: スロットの `seq` が期待と違う |
| `Invalid` | 読み手: payload の検査に失敗 |
| `Reset` | Linux 側: 世代番号が変わった（RP1 が再初期化された）。RP1 側（rp1-link の端点）: shm の窓が失われた（PERSTn、§3.2） |
| `NotReady` | Linux 側: 世代番号が奇数 / ヘッダーが無い |
| `Mismatch` | Linux 側: note の SHA-256・型 ID・名前が合わない |

rp1-linux は `rp1_linux::Error` を返す: 上の誤りは `Proto(..)`（`Lost(n)` だけは `Lost(n)`）、ほかに `Io`、`Timeout`（`recv(timeout)`・
`wait_ready` などの期限切れ）、`Busy`（その端点を別の所有者が開いている）、`Unknown`（note にその端点が無い）、
`PeerDown { core, state, reason }`（端点を受け持つコアが停止・panic・fault。眠るたびに状態語を見る）、`LinkDown`（BAR2 が
`0xffff_ffff` を読む）、`Abi`（状態語の版が違う）。

## 8. 決定（2026-10-23）

1. link ページ: 共有 SRAM の最後の 16 KiB を使い、ファームのイメージは 48 KiB に収める。将来リングを Linux の DDR だけに置く実装（`placement = "linux"`）を選べるよう、宣言と note に項目を予約する（§1.2）。
2. 満杯時: 既定は `reject`（`Full`）。上書きする `overwrite` も選べる（§2.3）。
3. 通知の間引き: 相手の `waiting` が奇数で、まだ通知していない値のときだけ通知する（2026-11-05、旗から眠りカウンタへ変更）。
4. Linux プロセスの再起動: `tail` を共有メモリに残して続きから読む。

## 9. ファームの状態語（link ページ 0x40〜0xbf）

すべて `u32` LE。書き手は 1 つ: `EPOCH` / `ABI` は proc0、コアのブロックはそのコア。RMW は無い。

| オフセット | 語 | 内容 |
|---|---|---|
| 0x40 | `EPOCH` | proc0 が起動時に 奇数 → 両ブロックのゼロ化 → `ABI` → 偶数 の順に書く。`ABI` が一致していれば前の値（奇数なら 1 つ下の偶数）+ 2、でなければ 2。和が 0（`0xffff_fffe` からの桁あふれ）なら 2 にし、有効な `EPOCH` は 0 にならない（起動時ゼロの語がどの起動にも一致しない） |
| 0x44 | `ABI` | `"RL"` + 版 `u16 = 3`（版 3 で `PLAT_PCIE` / `PLAT_SCMI` を追加） |
| 0x48 | `PLAT_PCIE` | STATIC: proc0 の `platform::prepare` が最初に 1（初期化中）を書き、`Prepared::start` が IRQ53 の有効化前に 2（Up）か 4（DetectorOff）を書く。以後は IRQ53 だけが書く（3 = Lost、4 = DetectorOff）。bits 0〜7: 0=未開始、1=初期化中、2=Up、3=Lost、4=DetectorOff。bits 8〜15: DetectorOff の理由（1=武装時に `PCIE_INTF` ≠ 0、2=空の入場 16 回）。bits 16〜31: Lost を検出したときの `PCIE_MONITOR2[31:16]` |
| 0x4c | `PLAT_SCMI` | STATIC: SCMI の担当コア（宣言の `services.scmi.core`、既定 proc0）が書く。proc0 なら init が IRQ57 の有効化前に Serving を公開し、以後 IRQ57 が更新する。proc1 なら proc1 の `main` 前の開始処理が IO_BANK1 線の有効化前に公開し、以後その線のサーバーが更新する（proc0 は書かない）。bits 0〜7: 0=未開始、1=Serving、2=Quarantined。bits 8〜15: 予約（0）。bits 16〜31: Serving 中の要求数（飽和）、それ以外は 0 |
| 0x50〜0x7f / 0x80〜0xaf | proc0 / proc1 のブロック | 下表 |
| 0xb0〜0xbf | 予約 0 | |

| ブロック内 | 語 | 内容 |
|---|---|---|
| 0x00 | `STATE` | 0 未起動、2 実行中（各コアの `main` の前に rp1-rt が書く）、3 停止（`status::stop`）、4 panic、5 fault。他は予約 |
| 0x04 | `REASON` | 停止のコード / fault の例外番号 |
| 0x08 | `LINE` | panic の行（feature `panic-location` のときだけ。既定は 0）/ fault の積まれた PC |
| 0x0c | `AUX` | fault の CFSR |
| 0x10 | `BEAT` | 最後の `status::beat()` の TIMER µs（下位 32 bit）。変わったかだけに意味がある |
| 0x18〜0x2b | `FILE` | panic のファイル名の末尾 20 バイト（NUL 埋め、`panic-location` のときだけ） |

- 終端の状態（3 / 4 / 5）は、詳細 → barrier → `STATE` の順に、critical section の中で「今 2 か」を見てから書く。上書きしない。
- `beat()` は TIMER の読み出しと store を 1 つの critical section で行う（ハンドラの心拍を古い値で上書きしない）。
- `start` より前（起動コードが `STATE` を実行中にする前）の panic は記録しない。
- panic の位置は既定では記録しない。ハンドラが `PanicInfo` を読むと、全 panic 箇所の `fmt::Arguments` と、
  unwrap したエラーの `Debug` 実装がイメージに残り、2.5〜4.7 KiB 増えた（STATIC、2026-11-17、当時のワークスペースの全ファーム構成の
  `cargo rp1 check` の image_bytes の前後差）。2026-11-30 の `lab/servo-skeleton` では 6,256 B、feature `outputs` で
  7,648 B（STATIC）。lab の大きい構成は 48 KiB に入らなくなる。余裕のあるファームだけ
  rp1-rt の feature `panic-location` で有効にする（`examples/dual-core`）。
- Linux（`rp1_linux::Monitor`、`Firmware::status` / `health`）:
  - `status()`: `ABI` が一致し `EPOCH` が偶数で前後同じときだけ返す（それ以外は `NotReady`。一度も起動していない場合も同じ）。
    `"RL"` で版が違う `ABI`（版 2 のファームなど）は、両方の版を書いたエラー。`PLAT_PCIE` / `PLAT_SCMI` は rp1-proto の
    `PcieState::from_word` / `ScmiState::from_word`（rp1-hal と共用）で解釈し、`linux-status` は `pcie=Up scmi=Serving(requests=N)` の形で出す。
    `STATE` が終端のときに限り、barrier の後に読んだ詳細は確定した値。実行中の詳細は返さない。2 つのコア・`BEAT`・`SHM_*` が同じ時点の値である保証は無い。
    BAR2 が `0xffff_ffff` を返したらリンク断のエラー。
  - `health(window)`: 終端・未知の状態のコアは `Down`。宣言 `heartbeat` のあるコアの `BEAT` を
    `max(window, 2 × 宣言した周期の最大)` あけて 2 回読み、変わらなければ `Stalled`。宣言どおりに打つコアを `Stalled` と言わない。
  - `Monitor::open()` は `rp1:link` を読み取り専用・ロックなしで開く（HW、2026-11-18: 標準カーネルの実 OS と BusyBox 環境で UIO の読み取り専用 mmap を確認）。


## 10. Link wake（NOTE v3）

**STATIC.** IRQ リンクは既定で、ELF type `0x52503103`、NOTE descriptor version 3、
DT `rp1,abi = <3>` を生成する。critical TLV `LINK_WAKE`（`0x24`、16 B）の
byte layout は [宣言と NOTE §2.4](declaration-and-note.md#24-link-wakenote-v3)。
Linux は `Firmware::open` で v3 を、`Firmware::open_legacy` で v2 を開く。
ファーム、ローダー、DT、クライアントを同じ ABI に揃える。
SHM の無い NOTE v3 は `LINK_WAKE` を省略する。
MSI-X vector 29 の owner は 1 コア。v3 の `rp1-to-linux` ring で `notify = "irq"`
を宣言できるのは owner のコアだけ。別コアからこの vector を使うには owner への通知が必要になる。

### 10.1 Link SRAM mailbox

各語は aligned LE `u32` で、初期化後は単一 writer。proc0 の `rp1-rt::status` 初期化は
`0xc0..0xff` をゼロ化する。proc0 は提供 caps を書いてから `BOOT_EPOCH` を公開する。
`BOOT_EPOCH` は status の `EPOCH` のコピーで、mailbox と提供 caps の公開を示す。
proc0 は PCIe の初期化前に mailbox を公開する。Linux は UIO を enable し、世代と
caps を照合してから ticket を arm/readback する。request と opcode を BAR2 で commit/readback
し、proc0 の startup force を設定して同じバンクで readback する。proc0 は force を
CLR/readback して SEV し、request・PCIe・期限を再確認する。両側の通常の起動待ちは
IRQ と絶対期限を使う。旧 wire の client は従来の再確認を使う。

| Offset | Field | Writer | Commit |
|---|---|---|---|
| `0xc0` | `BOOT_EPOCH` | proc0 | `BOOT_EPOCH` |
| `0xc4` | `OFFERED_CAPS` | proc0 | `BOOT_EPOCH` |
| `0xc8` | `REQUEST_EPOCH` | Linux | `SHM_REQUEST`（`0x20`、opcode 3）。旧 epoch の要求を置換する場合はこの語 |
| `0xcc` | `REQUEST_SEQ` | Linux | `SHM_REQUEST` または置換時の `REQUEST_EPOCH` |
| `0xd0` | `REQUIRED_CAPS` | Linux | `SHM_REQUEST` または置換時の `REQUEST_EPOCH` |
| `0xd4` | `ACCEPTED_CAPS` | proc0 | `SHM_STATUS`（`0x1c`） |
| `0xd8` | `RESULT_SEQ` | proc0 | `SHM_STATUS` |
| `0xdc` | `WAIT` (arm) | Linux | 同じ語を readback |
| `0xe0` | `SEQ` | vector owner | 同じ語を readback、次いで pulse |
| `0xe4` | `ACK` | Linux | 同じ語を readback |
| `0xe8..0xff` | 予約 0 | proc0 (初期化) | — |

proc0 は現 boot と epoch が異なる要求を無視し、同じ期限で待つ。Linux の writer は UIO
の排他ロックを保持したまま、旧 epoch の opcode 3 が残っていれば `REQUEST_SEQ` と
`REQUIRED_CAPS` を書き、barrier 後の `REQUEST_EPOCH` で置換を commit する。proc0 は
現 epoch を acquire してから置換後のフィールドを読む。同じ boot の不正要求を拒否した結果は
その boot に保持する。

`SHM_STATUS` の `0x12`（`StaleRequest`）は初期の v3 との互換性のため予約する。
Linux は要求の seq が一致する場合に再起動として扱う。

`RESULT_SEQ` は応答した `REQUEST_SEQ` と同じ値を使う。Linux は `SHM_STATUS` の acquire 後、
同じ boot epoch/request の結果を使う。要求を受け取る前に期限が切れた場合の `RESULT_SEQ`
は 0。proc0 は DDR を readback し、世代と結果、最後に status を SRAM に commit/readback
して SEV する。proc1 が vector owner の場合は専用 force で引き渡し、proc1 は起動時にも
mailbox を確認する。IRQ53 の窓喪失を Ready と起動エラーより優先する。

**STATIC。** 初期化でゼロ化する範囲はヘッダーの 64 KiB マッピング（ヘッダー本体を除く）、
NOTE に宣言した DDR マッピング（パディングを含む）と対応する SRAM 部分。予約全体は ATU に
割り当て、宣言したマッピングの間や末尾にある未公開の部分は初期化対象外とする。

### 10.2 Ring と ticket

128 B の制御部と slot の位置は §2 と同じ。各語は aligned LE `u32`。表は各部の先頭からの位置。

| 用途 | arm（待機側） | seq（通知側） | ACK（待機側） |
|---|---|---|---|
| RX | `ctrl+64`（読み手） | `data+68`（書き手） | `ctrl+68`（読み手） |
| credit（reject） | `data+72`（書き手） | `ctrl+72`（読み手） | `data+76`（書き手） |
| RPC reply head | `ctrl+76 RPC_WAIT_HEAD`（読み手） | RX と共用 | RX と共用 |

1. 待機側は次の奇数を arm し、同じアドレスの readback を済ませてから条件を再確認する。
2. 通知側は data/tail/terminal の commit を同じ窓の readback で完了し、arm を読む。新しい
   奇数なら `seq = arm` を commit し、同じアドレスを readback してから pulse する。
3. 待機側は現在の arm と一致する seq を観測したときだけ ACK できる。同じアドレスを
   readback する。取消しは `arm + 1` を commit/readback する。現在の arm 以外の seq/ACK
   は効力を持たない。待機側は shared vector の起床ごとに全条件を再確認する。
   Linux の RPC は ready を確認して即座に解除するとき、同じ BAR2 制御窓に ACK → arm
   の順で公開し、最後の arm の readback で両方を完了できる。
4. arm は `0xffff_fffd` から `1` へ回り、現在の seq と直近の ACK に等しい候補を飛ばす。
   同じ世代の reopen は保持した arm から進む。通知側は arm の取得から seq の commit までに
   その待機側が `2^31 - 3` 回の新規 arm を行う前に完了する。通知側が停止している間は seq が
   固定され、ACK は保持値かその seq のみを採れるため、最大 2 候補を飛ばしてもこの範囲で
   arm は再利用されない。
5. 同じ世代で通知側を引き継ぐときは、旧 writer を停止・排出する。条件がまだ ready で、
   現在の奇数 arm に対し `seq == arm && ack != arm` なら、引継ぎ時に一度 recovery kick する。

### 10.3 初期化と失効

DDR header v2 は §1.3 の 64 B 形式で、offset 8 の版は 2、offset 56 / 60 は boot epoch /
accepted caps（いずれも LE `u32`）。ring ticket は `(boot_epoch, generation)`、
mailbox ticket は boot epoch に属する。proc0 は旧 writer を停止し、posted writes と DMA を排出してから
領域を再利用する。新しい boot epoch の世代は 2 から始まり、同じ epoch では未使用の偶数へ進む。
世代の再利用が必要になればその boot の DDR 初期化を拒否する。

proc0 は新世代の直前の奇数を書いて readback する。その間に全 ring の RX/credit の
arm/seq/ACK をゼロ化して各語を readback し、header を書き、最後に偶数世代を commit/readback
する。Linux は Ready の status、NOTE digest、boot epoch、偶数世代、accepted caps を照合する。
奇数世代、別の世代、別の boot epoch は既存の ring handle を失効させる。

### 10.4 Linux のデータ待ち

**STATIC · 2026-11-28.** v3 の Linux session は `rp1:irq` を排他 `flock` と
`O_NONBLOCK` で開き、初回に 4 byte の `write(1)` を行う。WaitSet は
対象の RX ticket と link ticket を arm/readback し、世代・終端・全 RX の
head を再確認してから元の絶対期限まで `ppoll` する。`RPC_REPLY_WAKE` 未合意時の
IRQ RPC は RX ticket を arm して再走査し、返信がなければ mailbox ticket を arm して
再確認してから待つ。
4 byte の count を受けたら
`write(1)` を完了してから再走査する。空振りでは同じ ticket と期限を使う。
取消し時はその WaitSet の ticket を解除する。

期限時も最初に未読 count を取り込む。可視の終端、世代の無効化、確認した PCIe
断は `PeerDown`。count がなく ready を発見した場合は `late` を加算する。
明示期限の readiness API は `NotifyLost` を返し、データは取得可能なまま残す。
相対期限の readiness/receive と RPC は ready またはデータを返す。count が期限後に
届く場合もある。進捗が見えない場合は `Timeout`。owner が終端を書かずに停止した
場合も含む。相対待機の `None` はタイマーなしで待つ。有限時間での停止検知には
`Monitor` の heartbeat または独立 supervisor を使う。
既知の再起動は host の旧 session と writer を明示的に破棄する。
boot epoch が数値として再出現する場合、この識別には運用側での失効と排出が必要になる。
owner の panic/fault から期限より早く起床するには独立した supervisor が必要。
`WaitSet` の fd と独立した監督 fd を一緒に poll する。監督側で切断を確認したら
`dispatch_supervisor` を呼ぶ。これは BAR2 を読まずに、その session を
`PeerDown(Supervisor)` で失効させる。再接続は旧 writer の停止・排出を確認してから行う。

### 10.5 RPC request 内の返信通知

**STATIC · 2026-11-28.** `RPC_REPLY_WAKE`（bit 3）を合意した IRQ RPC では、
返信通知を要求する slot の seq を `index ^ 0x80000000` として書く。RP1 は
期待する 32-bit index とこの符号化の両方を照合する。通知なしの要求は通常の seq を使う。

Linux は要求を公開する前に listener を初回 enable する。同じ BAR2 SRAM 窓の
世代を readback して要求 head の書き込みを完了し、世代を照合してから force を書く。
ローカル DDR に返信があれば取得する。reply ticket が未 arm の間、RP1 は RPC の
pulse を送らない。

返信がなければ Linux は既存 count を受領して再 enable し、再走査する。まだ空なら
待つ返信の head を RX control の offset 76 に書き、RX ticket を arm/readback
して再度 force を書く。RP1 は DDR の返信 head を readback し、指定 head の
通知付き返信が未消費なら、その ticket に一度だけ pulse を送る。再度の force は
arm より先に返信を公開した場合にもこの確認を起こす。Linux は count を取り込み、
ticket を確認して返信を取得する。期限時には count がなくても返信を取得できる。
期限切れの後や shared vector 上では、遅れて届いた count が次の待機をデータなしで一度だけ起こす場合がある。
通知できる owner は終端状態も同じ vector で伝える。Linux は起床時と期限時に検証する。

### 10.6 Full と credit

**STATIC.** `CREDIT_WAKE`（bit 2）を合意した IRQ reject ring では、書き手が
Full を観測したときだけ credit を arm し、readback の後に tail を読み直す。
読み手は tail を進めた後、同じ窓の readback を済ませてから arm を読み、
新しい奇数 ticket があれば credit seq を公開して通知する。

| ring | tail と seq の readback | 通知 |
|---|---|---|
| RP1 → Linux | Linux の BAR2 SRAM | RP1 の data doorbell |
| Linux → RP1 | RP1 の outbound DDR | owner の MSI-X 29 |

Linux は `RingTx::wait_writable(end)` または `send_until(&value, end)` で待つ。
RX と credit は同じ listener と `WaitSet` を使う。RP1 の単独 wait は core-local
`WaitContext` と絶対期限を借りる。明示 poll と overwrite ring は credit を使わない。

RP1 の `respond` と `serve` は reply 枠を予約してから最大 8 件を処理する。
reply が Full なら credit、request が空なら RX を待つ。doorbell ISR は force の
CLR/readback と SEV を行い、thread が全 endpoint を再確認する。RPC client は
未回収 request ごとに一つの reply 枠を残し、等しい深さに達すると Busy を返す。
この予約により閉じた RPC の両リングでは credit を使わない。RP1 は要求を読み終えても
credit を公開せず、返信が Full でも credit を arm しない。要求 force は次の要求の
BAR2 readback で返信 tail の公開を完了してから行う。期限後に届いた返信は次の呼出しで
順に回収し、期限切れの request を再送しない。


### Link-wake hardware acceptance

| Test | Result | Evidence or next fixture |
|---|---|---|
| Live PERSTn disconnect → `PeerDown(LinkDown)` ≤15 ms and zero stale stores or ACKs into the next generation | **NOT RUN** | Full-board restart terminates the Linux observer. Root-port unbind produced a kernel teardown warning and left live BAR2 access unverified. The remaining test needs a RAM-root bench with a safe RP1-only reset, or the M5 fixture. |

## 11. lease と arm（模型だけ。配線なし、wire 未凍結）

安全出力を Linux が生かし続けるための 1 語。`rp1_proto::safety::lease`（feature `unstable-safety`）とホスト模型だけがあり、語の置き場所・宣言・`rp1-link`・`rp1-linux`・監視 ISR の配線はまだ無い。

```
LEASE       Linux が書く   arm << 4 | feed     arm 28 bit は監視が提示した世代。feed 1..15 を順に、0 = その arm の取消し
SAFE_STATE  監視が書く     arm << 4 | state    0 Off, 1 Idle（arm は提示）, 2 Preparing, 3 Armed, 4 Exhausted, 5 Blocked
TRIP_ARM, TRIP_REASON, TRIP_AT_LOW, TRIP_AT_HIGH   監視が書く。TRIP_ARM を最初、SAFE_STATE を最後に書く
```

- 監視（`Watcher::tick`、周期 S）: 提示は Blocked で条件が揃い、latch が 1 周期変わらず、前の提示から 1 s 以上の tick に 1 回だけ。Idle は提示と同じ arm の feed で Preparing（`PREP = A`）。
  Preparing は latch・条件、期限（最後に受け取った feed の tick から L）、`LEASE` の順に、Armed は期限、latch・条件、`LEASE` の順に見て、arm 違い・取消しで抜ける。
  Armed に入っても `last_feed` は数え直さない。Preparing からも Armed からも、抜ける時は `PREP = 0`、理由と時刻を記録して Blocked。
- Linux（`Lease`）: lease lock を取ったら必ず `take`（`LEASE` を読み戻し、`SAFE_STATE` の arm A を読み、`A << 4 | 0` を書く）。以後 A より新しい提示だけを使う。
  `SAFE_STATE` が全 1（線断）なら何も書かずに失敗する。`arm` は提示を待って要求し、Armed まで feed する。Armed のまま次の `arm` を始めると、持っている arm を先に取り消す。
  通常の feed は、直前に store した呼び出しが読んだ時刻との差が g = floor(S/8) 未満なら store しない。新しい arm の要求は常に store する。feed の番号は arm をまたいで 1..15 を回る。
  arm を待つ間、自分の使えない arm（`take` で読んだ A 以下）がまだ Idle・Preparing・Armed に見えれば、`A << 4 | 0` を書き直す（取消しも g の間引きに従い、`take` の取消しも 1 回の store に数える）。
  死んだ前任の古い語が取消しの上に着いても、これで提示が引っ込む。
- `read_trip`: `SAFE_STATE` → 理由・時刻 → `TRIP_ARM` の順に読み、Blocked・Exhausted なら `TRIP_ARM == arm`、他なら `TRIP_ARM < arm` の時だけ採る。
  `SAFE_STATE` は 1 回で足りる。記録は arm ごとに 1 回で `TRIP_ARM` は増えるだけ、最初に書いて最後に読むので、新しい記録の語を 1 つでも読めば `TRIP_ARM` も新しく、比較で落ちる。
- `Timing::feed_fits(F, M)` の条件は `g > 0`、`F + g + S + M <= L`、`S + M < 13g`（g = floor(S/8)）。F は feed の store が出る間隔の上限（呼び出すスレッドの preempt を含む）。S + M は連続する `LEASE` 読出し間隔の上限。
  規則はこの関数で、build の検査はまだ無い（F5 で作る予定。今これを呼ぶのは試験だけ）。

**STATIC（ホスト模型、`safety::tests`）**: 自作の幅優先列挙器で、監視の tick・前任 P・後任 Q・trip の読み手・環境の全 interleaving を、実コードを 1 アクセスずつ止めて調べる
（5×10^6 状態・120 s・1 GiB のどれかを超えたら不合格）。行ごとに 1 つ以上の規則を外した変異で反例が出ることも試験にしている。調べた領域は次のとおりで、これより広い主張はしない。

共通の縮約（全部の行）: L = 4S、prepare = 4S、1 s → 2S（提示の間隔は L・prepare と比べないので論理は同じ。提示間隔 ≫ L の比は見ていない）。
模型の tick の実行中は時間が進まず、監視と Linux は同じ整数時計を使う。監視だけが読む語（latch・条件・PREPARED）は tick の開始で変わる（m4 の直前だけ別に trip が入る）。Q は P の死後に 1 度だけ始まり、死なない（3 人目の引継ぎは見ていない）。
下の「呼び出しは時間 0」は、Linux の 1 回の呼び出しの中で時間が進まないこと（止まるのは呼び出しの間、死は任意の step）。その行では、生きた client の store は発行と同じ時刻に着く。

| 行 | 領域 | 結果 |
|---|---|---|
| A1（Preparing・Armed）、A2、A8（引継ぎ） | 時刻単位 S/2、間引き S/2、M = S、呼び出しは時間 0、P と Q は任意の呼び出しで諦める・取り消す、P は死ぬ | 成立 |
| 同上、呼び出しの中で時間が進む | 同上（Q は諦めない）、生きた client の store が遅れて着く。trip 報告だけの半分と条件の破れだけの半分に分けた（下） | 成立（3.24M と 1.76M） |
| 同上、drain なし（読みは自分の store だけを着かせる） | 同上で trip 報告・条件の破れなし、M = S/2 | A1・A8 成立 |
| A2、A3、A3b（直前 1 周期に trip 報告が無いこと） | 引継ぎの 1 行目と同じ | 成立 |
| A4、A7 | S/2、P だけ、P は死ぬ（死んだ P の store が遅れて着く） | 成立 |
| 同上、呼び出しの中で時間が進む | S/2、P だけ、P は死なず諦めない、生きた P の store が遅れて着く | 成立 |
| A10（Q が要求した arm で監視が 1 s + prepare + 4S 以内に Armed） | 引継ぎの 1 行目から Q は諦めない。任意の状態から trip なし・条件成立・owner は prepare − S − M 以内・Q が毎単位動く。上と同じく 2 つに分けた | 成立（2.70M と 1.63M） |
| A10、drain なし、calm の宣言から数える | trip 報告なし、P は諦めない、M = 0 | **反例**（前任の古い語は calm の後いつ着いてもよいので、上限は数えられない） |
| A10、drain なし、前任の最後の store が着いてから数える | trip 報告・条件の破れなし、M = S/2、P は諦めない・取り消さない（死は任意の step） | 成立（後任の再取消しで。再取消しを外すと反例） |
| A9 | S/2、Linux client なし（Blocked と Idle からの記録。`read_trip` は Blocked・Exhausted とそれ以外しか区別しない） | 成立 |
| A5、A6、A7（feed の余裕） | 時刻単位 S/16、間引き S/8、P だけ、F 以内に必ず呼ぶ、owner は直ちに準備、tick の遅れは 0・M − 1・M、L ∈ {4S, 4S + M − 1}、M ∈ {0, S/8, S/2}、呼び出しは時間 0 | 成立 |
| A5、A7（feed の一周） | 同上で L = 4S、F = S/2、M ∈ {9/16 S, 10/16 S, S}、呼び出しの中で時間が進む | M = 9/16 S で成立、10/16 S 以上で早い trip（遅い trip は無い） |
| A5（整数の間引き） | S = 15、L = 60、M = 0、F = 1、および S = 23、L = 92、M = 2、F = 2 | 前者は一周して早い trip（式で拒否）、後者は成立 |

A10 の終点は、生存中の Q が要求した arm に対して監視の状態が Armed に入った時点。Q の `poll_arm()` が `Ready(Ok(A))` を返すまでの時間は模型の範囲外。

- **行の分け方**（1 つの行では上限の 80 % を超えた: 引継ぎ・呼び出し中の時間 4.67M、A10 4.28M）: 環境が trip を報告する半分（条件は常に成立）と、条件を破る半分（報告なし）。
  両方ある実行は、条件を破った tick を「その tick にコア 0 の報告」に替えた前の半分の実行になる: どちらも Idle・Preparing・Armed では `broken` で block し（理由はこの行では読まない）、
  Blocked ではちょうどその tick だけ提示を控える（報告は latch を 1 周期不安定にし、次の tick では安定に見える。条件も次の tick では成立）。違うのは `seen`・`acked`・latch の数だけで、
  これを読むのは監視自身の比較だけ。m4 の直前の報告は前の半分にある。
- A10・drain なし・前任の最後の store から数える行で「P は諦めない・取り消さない」とした縮約は結論を弱めない: P の古い語は floor 以下の arm しか名指せず、監視は新しい arm の Idle ではそれを無視し、
  Preparing・Armed では feed でも取消しでも同じ `Disarm`、古い arm の Idle では取消しの方が後任を助けるだけ。
- 式は締まっている。M > 0 の全点で、F を式の上限より S/8 大きくすると lease が切れる（L = 4S を含む）。M = 0 では tick が k·S の格子に乗るので、上限に届くのは L − M + 1 が S の倍数の時だけ。
- feed の番号は 15 で一周する。時計を読んでから store を出すまでに次の呼び出しの直前まで遅れうるため、15 回の store の最短幅は 13g。
  連続する `LEASE` 読出しの間隔が 13g に達すると、番号が一周して「feed なし」に見え、早く trip しうる。S が 8 の倍数の場合だけ `S + M < 13g` は `8 × M < 5 × S` と等価になる。
- 前提（HYP、実機未確認）として、実時間の `LEASE` 読出し間隔を S + M 以下に収めるには、IRQ 入場の遅延に加えて、入場から読出しまでの可変遅延を含める。
  監視と Linux の時計の速度差も含め、expiry 側では F と g の上限、周回側では g の下限と読出し間隔の上限を共通の時間単位で保証する。
- 前提: 別のプロセスの posted 書き込みは、出した順に RP1 に着く（実機では未確認の H）。安全性（A1・A8）はこれに依らない。A10 の上限を前任の死から数えることだけが依る。
  前提が無いと、死んだ前任の古い語が後任の取消しの後に着いて取消しを上書きし、監視は Idle(A) のまま提示を引っ込めない。後任は A 以下の arm が見える間取消しを書き直すので、
  古い語が着き終われば 1 s + prepare + 4S 以内に監視が Q の arm で Armed になる（模型）。古い語がいつまでに着くかの上限は前提の側に残る。再取消しの無い版は上限なしに待ち続けた（M2a の反例）。

## 12. 安全出力の gate（lease なしで配線済み、wire 未凍結）

`rp1_proto::safety::gate`（feature `unstable-safety`）: 安全出力を FORCE する手順、監視が RELEASE する手順、owner の準備と駆動、各コアの backstop。
共有 SRAM の語と IO_BANK0 / PADS_BANK0 のレジスタへのアクセスは全部 trait `Io` を通る（1 呼び出し 1 アクセス）。
rp1-hal の `safety`（`[package.metadata.rp1.safety]`、[safety.md](safety.md)）が同じ関数をハードウェアの `Io` で動かす。語は RP1 の中だけの共有 SRAM にあり、
lease の語（§11）と同じく wire にはまだ載らない。core の終わりは `gate::end`（`fault` はその Fault 版）。

```
LATCH[c]   コア c が書く     trip の報告数。+1 は PRIMASK の中で（読みと書きを同じコアの割り込みが割らない）
ACKED[c]   監視              今の提示が知っている報告数（提示の tick にだけ書く）
PERMIT     監視              出力を許した arm。0 = なし。release の最後に A、監視の FORCE の最初に 0
PREP       監視              owner に準備を求める arm。0 = なし
MON_BEAT   監視              監視の tick の入口で +1
PREPARED   owner             準備を終えた arm
LOCAL_ARM  owner             lease なし製品の arm 要求
```

- FORCE（`force`、誰でも・いつでも・待たない）: EN を先頭に、ピンごとに CTRL 全体（FUNCSEL + OUTOVER 2/3 + OEOVER 3）と PADS 全体（OD = 0）を store、各 store の直後に同じレジスタを readback（PADS は IO_BANK0 と別の slave なので、その store は PADS 自身の readback が完了させる）。
  alias（SET / CLR / XOR）は使わない。監視の FORCE は `PERMIT = 0` を先に書く。
- RELEASE（`release`、監視の tick の中だけ）: m2 PRIMASK を立てて latch を読み直す → 出力ピンの RUN 語（FUNCSEL だけ）、EN を最後に、各語の直後にその CTRL の readback → m3 DSB
  → m4 latch と両コアの状態語をもう一度読む（違えば FORCE して失敗）→ PRIMASK を戻す → m5 `PERMIT = A`。
- trip の報告（`report_trip`）: `LATCH[me] += 1`（PRIMASK）→ DSB → FORCE。どの文脈から呼んでもよい（thread、割り込み）。
- core の終わり（`end`、`fault` はその Fault 版。`status::finish` の詳細の後）: 状態語（Stopped / Panicked / Fault）→ DSB → FORCE。報告と同じく「印が先、FORCE が後」。FORCE を先にすると、その FORCE を上書きした release が m4 で
  状態語を Running と読み、Armed・EN = RUN が監視の次の tick まで残る（模型の反例、B9）。この順で §10 の「owner の panic・fault」の上限は、release と競合しても
  **例外入場 + 状態語の store と DSB + W**（release の RUN が後に着いた場合も m4 が状態語を見て FORCE するので、その間の EN は B2 の窓 W_r の中）。前の順では競合時 S + M + W だった。
- owner（`Owner`、呼び出しは全部 1 つの文脈）: `service` は `PREP` に新しい arm が出たら IDLE を発行してから単調時計を読み、そこから `settle()` が過ぎた後の呼び出しで `PREPARED = A`。`PREP` が 0 か別の arm になれば準備を捨てる。
  `drive` は d1 `PERMIT` を読み（0 なら `NotArmed`）、d2 snapshot の session と arm を照合（違えば `Stale`）、d3 指令を計算、d4 `PERMIT` を読み直し、d5 書く。
- backstop（`Backstop`、各コアの SysTick）: 自分の報告が `ACKED` に入っていない間、毎回 FORCE。`MON_BEAT` が 4S 動かなければ、その停止につき 1 回 trip を報告し、動くまで毎回 FORCE。
  監視コアでは監視の tick が backstop を兼ねる（Armed 以外では毎 tick FORCE、Armed では latch の変化で trip）。

**STATIC（ホスト模型、`safety::tests::gate_model`）**: M2a と同じ列挙器（5×10^6 状態・120 s・1 GiB のどれかを超えたら不合格）で、2 コアの全 interleaving を実コードを 1 アクセスずつ止めて調べる。
コア O（owner）の thread（`service` / `drive` / `report_trip`）、SysTick（backstop）、別の割り込みからの `report_trip`（一部の模型。2 つの割り込みは入れ子にしない）。コア M（監視）の thread（`report_trip`）と監視の tick。
割り込みは thread を任意の step で横取りする（PRIMASK の間は除く）。store はコアごと・宛先（共有 SRAM / APB）ごとの深さ 2 の FIFO に入り、任意の時点、同じコアの同じ宛先からの load・readback、DSB、満杯の時に古い順に着く。止まったコアの FIFO も着く。
**ピンの語**: G3 では CTRL の store を 1 つずつ別の step にするので、2 コアのピンの語は語単位で入り交じる。G1・G2・G4 では CTRL の store は直後の自分の readback と同じ step で着く（各 store に readback が続くので、store が FIFO に残ったまま相手の step が入ることは無い）。
PADS の store と readback は次の step に入る（値は常に SAFE の語）。readback の値は gate が使わないので、replay の load にはしない。1 step で複数の store が着くことがあるので、ピンの性質は着くたびにも調べる。

| 行 | 性質 | 落ちる変異 |
|---|---|---|
| B1 | 報告が着き、release の RUN 語も全部着き、生きた監視コアで tick も release も走っていない時点より後に始まった SysTick が終わる時、報告が提示に入っていなければ EN は SAFE。backstop（O）は O の報告、監視の tick（M）は両コアの報告について。監視コアが生きている間に走る tick・release の中は B5 が受け持つ | backstop なし |
| B2 | EN = RUN かつ `PERMIT = 0` は、監視の tick の最中・release の窓（最初の RUN 語から `PERMIT = A` が着くまで）・監視コアの停止後（B6 が上限）だけ。窓の間に owner が書いた指令は IDLE | 監視の trip が FORCE しない、p1 なし、`PERMIT` を m2 の前 |
| B3 | EN = RUN で出ている非 IDLE の指令は、snapshot の arm と owner が最後に読んだ `PERMIT` が一致 | d2 |
| B3b | 指令を計算している間に `PERMIT` が変われば、その指令は書かない | d4 |
| B4 | EN = RUN で出ている指令は IDLE か、今の arm の `PERMIT` の下で書いたもの | p3 の settle なし、IDLE 発行前に時計を読む |
| B5 | release が Armed(A) で終わる時、その EN の RUN 語が着いた時点の latch は、A を提示した時の `ACKED` 以下 | `ACKED` を Preparing で読み直す、m4 なし |
| B6 | 監視の停止・飢餓（≤ 8S）で、最後の `MON_BEAT` から 4S + 2S + 2M' 後に EN は SAFE。owner の停止で、P + 2S + 2M 後に EN は SAFE。backstop が停止を見た後に始まる最初の監視の tick は、その時の arm を Idle・Preparing・Armed に残さない | 停止の報告なし |
| B7 | EN = RUN の間、出力ピンが FORCE の語でない（FORCE と RELEASE が重なる µs の窓を除く）。FORCE の readback で、その後に RUN が着いていなければ EN は SAFE の語そのもの | FORCE で EN が最後、RELEASE で EN が最初、FORCE を SET alias で |
| B8 | 両コアの停止では B6 が破れる（模型が単一故障の範囲を示す） | — |
| B9 | fault handler が終わった後、EN = RUN は生きた監視コアで release か tick が走っている間（m4 が状態語を見る）だけ | FORCE を状態語より先に |

| 模型 | 中身 | 時刻 | 行 | 状態数 | 結果 |
|---|---|---|---|---|---|
| G1 interrupt reports, O stops | 監視、owner の `service`、thread と割り込みからの報告、backstop、コア O の停止（任意の step） | なし | B1・B2・B5 | 2.72M | 成立 |
| G1 interrupt reports, M stops | 同上で監視コアの停止 | なし | B1・B2・B5 | 2.89M | 成立 |
| G1 faults | owner の thread の報告、backstop、どちらかのコアの fault | なし | B1・B2・B5・B9 | 1.03M | 成立 |
| G1 watcher reports | 監視コアの thread の報告、backstop、どちらかのコアの停止 | なし | B1・B2・B5 | 0.54M | 成立 |
| G2 | 監視、owner の `service` と `drive`（snapshot の arm は W・W − 1・それより古い物）、PWM（周期境界で出る）、環境の報告（`LATCH` の +1 だけ） | owner の独立した settle 時計 | B2・B3・B3b・B4 | 1.92M | 成立 |
| G3 | 監視、owner の報告、ピン 2 本（EN と出力 1 本、CTRL は語単位）、ピンの CTRL への誤書き込み 1 回 | なし | B7 | 3.48M | 成立 |
| G4 | 監視、backstop、owner の `service`、監視の停止か owner の停止か監視の飢餓のどれか 1 つ | S/4 単位、tick は 0〜S 遅れ | B6 | 2.06M | 成立 |
| G4 two stops | G4 で両コアが止まる（飢餓なし） | 同上 | B8 | 0.44M | 反例（期待どおり） |

縮約（全部の行）: 監視は lease なし（arm の要求は環境の `LOCAL_ARM`。lease の経路は §11）。G1〜G3 では提示の間隔 0・準備の期限なし（条件の破れで同じ遷移に届く）、
backstop は常に `MON_BEAT` が動いたと見る（停止とその報告は G4。報告は `report_trip` で owner の報告と同じ store なので、release との競合は G1 が見る）、
誰も書かない語の load は別の step にしない。G2 では PWM の反映と別に時間を進められる。時計の経過は 1 settle 区間で飽和し、その区間が過ぎた時点までに発行済みの書込みのバス反映と PWM 更新が終わる。
IDLE を発行する前に時計が進む枝もある。順位で表す `LATCH` と `MON_BEAT` は、同じ観測窓の間に一周しないことが前提。比較される読出し・提示時の値・ACK のうち最も古いものから最新まで、各報告元の報告と tick はそれぞれ最大 2^32 − 1 件。
G2 は停止・backstop・報告元の FORCE なし（報告元の FORCE は EN を SAFE にするだけ）。G1 の割り込みの報告は一つの模型だと 4.25M（上限の 85 %）なので、止まるコアで 2 つに分けた
（1 つの実行で止まるコアは高々 1 つなので、2 つで全実行。どちらも全 actor を持つ）。
**報告元 2 つ（owner と監視コア）を同時に入れた模型は無い**（5×10^6 超）。論証（**I**）: 両方ある反例から片方 c' の報告を消した実行を作る。c' の latch が監視に効くのは
(i) tick 冒頭の不一致で block、(ii) Blocked で「1 tick 不変でない」ので提示なし、(iii) m2 / m4 の不一致で FORCE して block、の 3 つ。(i)(ii) は G1 の `healthy = false`（毎 tick 自由）が同じ store 列で再現する。
(iii) は c' = O の時だけ起きる（M の thread は tick の中で走れず、t1 は tick の最初の load で必ず着く）。その tick を「冒頭で healthy = false」に替えても tick の終わりの状態（Blocked、PREP = 0、EN = SAFE、
c 側の seen / acked）は同じで、違うのは途中の RUN の一瞬だけ。その一瞬に監視コアが止まる枝では、c = M は死んでいて B1 の対象外、c = O の報告は backstop が FORCE する。
c' の FORCE を消すのは EN を RUN 側に寄せるだけなので違反は残る。backstop は `LATCH[O]`・`ACKED[O]`・`MON_BEAT` しか読まない。よって B1・B2・B5 の違反が両方ある模型にあれば、片方だけの模型にもある。
同じ「block は healthy で代用できる」論法で lease つきの組み合わせも覆える（**I**、未検査）。
G4 は 1 呼び出しを 1 step（呼び出しの中の競合は G1〜G3）、store は出したその場で着く、提示の間隔 0・準備の期限なし、報告と指令なし、時刻単位 S/4（設計の S/8 は 5×10^6 を超えた）、M = M' = S、P = S。
これは §11.4 の拘束文（深さ 2 の FIFO、S/8）からの逸脱で、受け入れ済み（M2b のレビュー後の判断）。

- **「Armed なのに端子は SAFE」（記録した trace、`f3_a_late_force_leaves_armed_with_the_pins_forced`）**: 監視コアの thread の報告が t2 と t3 の間で tick に横取りされ続けると、監視は報告を見て Blocked、
  次の提示がその報告を承認し、owner が準備し、release で Armed になり、その後に t3 の FORCE が着く。全報告が承認済みなので監視も backstop も動かず、Armed・`PERMIT = A`・EN = SAFE が残る。
  安全側（出力は止まる）だが、gate のどの規則もここから出ない。出すのは §5.6 のピン照合だけなので、**S1a はピン照合を必ず含む**。
- m4 の FORCE を外しても時刻なしの行は破れない（G1 で成立を確かめた。続く trip が同じ tick で FORCE する）。m4 の FORCE は PRIMASK の中で窓を W_r に閉じる時間の規則で、§10 の行が受け持つ。
- 設計 §11.4 は m4 を B2 の変異に挙げるが、m4 が無い時に破れるのは B5（`PERMIT = A` のまま EN が RUN なので、B2 の語には出ない）。
- 前提（**H**、実機未確認）: APB の readback で自分の store が完了する、2 コアの APB store は readback の順に見える（m4 の論証全体がこれに載る。S1a の最初の実機項目）、`settle()` は IDLE の発行からバス反映と PWM の更新が完了するまでの上限。
  時間の上限（M、M'、W、W_r）は §10 の UNKNOWN のまま。PIO dead-man、ピン照合、PERSTn、lease との組み合わせは模型の外。
- 行の大きさの規則: どれかの上限の 80 % を超えた行は、次に変更する前に分ける（分けても全実行が残ることを論証する）。
