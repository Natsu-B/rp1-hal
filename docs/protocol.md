# 通信規約 rp1-proto

M3（proc0 / proc1）と Linux のユーザープロセスが共有メモリでやり取りする形式。実装は `rp1-proto`（no_std）1 つで、
M3 側（`rp1-link`）と Linux 側（`rp1-linux`）の両方がそれを使う。ホストで単体試験できる形にする。

STATIC（wire 4 layout 2）。ELF note type `0x52503104`、NOTE descriptor version 0x0204（`rp1_proto::note::VERSION`）、
DDR 領域ヘッダーの版 0x0204（§1.3）、DT の `rp1,abi = <0x204>`。ファーム、ローダー、DT、Linux のクライアントは同じツリーからビルドしたものを組み合わせる。
古い版の NOTE やヘッダーは読み手が拒否する（`note::Error::OtherType` / `OtherVersion`、`HeaderError::Incompatible`）。

**DOC。layout 2 は未凍結。** 単一の `rp1:shm` ノード、端点ごとの所有者語、リングの OFD lock、
fork 後の扱いと inode の同一性に関する規則がそろうまで凍結しない。

主張には根拠の強さを付ける: HW（実機で確認）、STATIC（コードと試験から）、DOC（データシートなど）、HYP（仮説）。

前提:

- STATIC: `ring` と `block`、双方向の `channel` と要求・応答の `rpc`。双方向の端点は 2 本の ring を使う。
- PCIe の書き込みは posted で速く、読み出しは往復が要って遅い。どちらの側も、定常のデータ経路（添字と payload）では「相手のメモリには書くだけ、読むのは自分の手元」にする。
  例外は attach 時に相手側の添字を 1 回読むことと、通知の前後の readback（§2.4、§3.3）。
- Linux カーネルは 16 KiB ページ（`6.12.75-v8-16k`）。UIO の mmap は 16 KiB 境界・16 KiB 単位。64 KiB ページのカーネルも将来ありうるので、
  DDR 側の領域は 64 KiB 境界にそろえる。

## 1. メモリの配置

### 1.1 2 つの場所

| 場所 | 大きさ | M3 から | Linux から | 置くもの |
|---|---|---|---|---|
| **link ページ**（共有 SRAM の 1 ページ） | 16 KiB（`0x2000_c000..0x2001_0000`、末尾 `0xff00..` の予約を除く） | ローカル（速い） | BAR2 経由。書き込みは posted、読み出しは遅い | Linux → RP1 リングの本体と head、RP1 → Linux リングの tail、通知の待ちフラグ |
| **DDR 領域**（BCM2712 の DDR、reserved-memory） | 領域は 64 KiB 単位、予約全体は 1 MiB 単位（1..16 MiB） | outbound 窓（0x8100_0000..）。書き込みは posted、読み出しは遅い | ローカル（uncached） | 領域ヘッダー、RP1 → Linux リングの本体と head、Linux → RP1 リングの tail、`block` |

- 配置は宣言で選べる（`placement`、§1.2）。v0.1 が実装するのは `reader-local`（既定）だけ。
- link ページは BAR2 の 16 KiB 1 枚を UIO（名前 `rp1:link`）で見せる。リングごとに別ページにはできない（共有 SRAM は 4 ページしかない）ので、
  link ページは全リングで共用する。ファームのイメージは残り 48 KiB（`0x2000_0000..0x2000_c000`）に収める。
- DDR 領域は `shm` ごとに UIO（名前 `rp1:<name>`）を分ける（権限を分けられる）。

### 1.1.1 link ページの先頭（`rp1_proto::link`、`rp1_proto::status`）

| オフセット | 内容 | 書く側 |
|---|---|---|
| 0x00〜0x23 | 固定語: ハンドオフ（0x00〜0x0c）、予約（0x10 / 0x14）、`SHM_GENERATION` / `SHM_STATUS` / `SHM_REQUEST`（0x18 / 0x1c / 0x20） | ローダー / Linux / proc0 |
| 0x24〜0x3f | 予約 0 | ローダー |
| 0x40〜0xaf | ファームの状態語（§9） | rp1-rt |
| 0xb0〜0xbf | 予約 0 | proc0 |
| 0xc0〜0xff | link wake mailbox（§4.1） | proc0 / Linux |
| 0x100〜0x1ff | 0x144 と 0x14c は起動と listener の所有者語（§4.1）。0x100 と 0x110〜0x123 は lease を宣言したファームだけが使う（§10）。ほかは予約 0 | proc0 / Linux |
| 0x200〜0x3eff | 宣言領域の SRAM 部分（下記の予約を除く） | 端点 |
| 0x17c0〜0x18bf | SCMI shmem | Linux / SCMI の担当コア（既定 proc0） |
| 0x3ec0〜0x3eff | LAB がある像のみ診断用。起動前にローダーがゼロ化 | lab |

**STATIC（wire 4 layout 2）。** 版は `(layout << 8) | 4`。layout 0 は凍結版用。
NOTE、DT、状態語、LINK_WAKE、DDR の版は 0x0204 と一致する必要がある。
DDR +8 は長さ 64 と合わせて `04 02 40 00` の 4 B を照合する。

### 1.2 配置の選択（`placement`）

| 値 | 内容 | link ページ | v0.1 |
|---|---|---|---|
| `reader-local`（既定） | 制御語とスロットを「読む側の手元」に置く（§2.2）。どちらも相手側へは書くだけ | 使う | 実装する |
| `linux` | リングを両方向とも Linux の DDR に置く。RP1 は DDR を読む（遅い）が、共有 SRAM を使わない | 使わない | 宣言・note の値だけ予約（選ぶとビルドエラー「未実装」） |

- 宣言: `[package.metadata.rp1] link_page = "16KiB"`（既定）。`"none"`（全リングを `placement = "linux"` にする構成）は名前だけ予約し、今のビルドは `"16KiB"` 以外を拒否する。
- note の SHM_REGION に `placement` を持たせ、critical 扱いにする（知らない配置の note は読み手が拒否する）。
- 将来 `linux` を実装しても、`rp1-linux` / `rp1-link` の公開 API（`RingTx` / `RingRx`）は変えない。違いは配置と内部の手順だけ。

### 1.3 DDR 領域の先頭（領域ヘッダー、64 バイト、DDR 領域全体で 1 つ）

| オフセット | 型 | 内容 | 書く側 |
|---|---|---|---|
| 0 | `[u8; 8]` | `"RP1SHM\0\0"` | RP1 |
| 8 | `u16` | 規約の版 = 0x0204 | RP1 |
| 10 | `u16` | ヘッダー長 = 64 | RP1 |
| 12 | `u32` | 世代番号（§4.2）。奇数 = 初期化中、偶数 = 使用可 | RP1 |
| 16 | `[u8; 32]` | note の SHA-256（Linux 側が自分の読んだ note と照合） | RP1 |
| 48 | `u32` | 領域数 | RP1 |
| 52 | `u32` | RP1 の起動からの経過（µs、生存確認用。任意） | RP1 |
| 56 | `u32` | 起動 epoch | RP1 |
| 60 | `u32` | 合意した capabilities | RP1 |

各 `shm` の位置（DDR・link ページ内のオフセット）は note の SHM_REGION にあるので、ヘッダーには目録を置かない。

## 2. ring

1 書き手 1 読み手、固定長スロット、深さは 2 の冪。添字は 32 bit で単調増加（`index & (depth - 1)` がスロット番号）。

### 2.1 スロット

```
u32 seq     書き手が付ける通し番号（= 書き込み時の head）。RPC の要求だけは返信通知の印に index ^ 0x8000_0000 も使う（§3.6）
u16 len     payload の長さ。宣言した型の size_of::<T>() と等しくなければならない（固定長）
u16 flags   bit0 = overwrite 書き込み中、他は予約 0
T   payload 8 バイト境界に 0 埋め
```

スロット長 = `8 + round_up(size_of::<T>(), 8)`。スロットは `data` 部の先頭 128 B（制御語）の後、`data+128` から並ぶ。

### 2.2 制御語と 2 つの部分

1 本のリングは `data` 部（読み手の手元に置く）と `ctrl` 部（書き手の手元に置く）からなる。どちらも先頭 128 B が制御語
（64 B の行 2 本）で、スロットを持つのは `data` 部だけ（`rp1_proto::shm`）。各語は aligned LE `u32`。

| 位置 | 語 | 書く側 |
|---|---|---|
| `data+0` | `head`（次に書くスロットの添字） | 書き手 |
| `data+4` | `head_hi`（`overwrite` のみ。`head` が `u32::MAX` から 0 へ回った回数） | 書き手 |
| `data+64` | `dropped`（`reject` で満杯のため拒んだ push の数。観測用） | 書き手 |
| `data+68..+76` | 通知語（§3.3） | §3.3 |
| `data+128..` | スロット × 深さ | 書き手 |
| `ctrl+0` | `tail`（次に読むスロットの添字） | 読み手 |
| `ctrl+4` | `tail_hi`（`overwrite` のみ。`tail` が回った回数） | 読み手 |
| `ctrl+64..+76` | 通知語（§3.3） | §3.3 |

| 向き | `data` 部（128 B + スロット） | `ctrl` 部（128 B） |
|---|---|---|
| RP1 → Linux | DDR 領域 | link ページ |
| Linux → RP1 | link ページ（小さい。128 B + 深さ × スロット長が link ページの予算に入ること） | DDR 領域 |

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
5. IRQ 通知は、同じ窓からの readback で公開を完了してから ticket を確認する（§3.3）。

読み手（`pop`）:

1. `head`（手元）を読む。`tail == head` なら空 → `None`。実装は前回読んだ `head` を持ち、それで空に見えるときだけ読み直す（読み直した後に barrier）。
2. barrier 後にスロット `tail` を読み、`seq == tail`（違えば `Corrupt`）と `len == size_of::<T>()`（違えば `Corrupt`）を確かめ、
   payload を普通のメモリへコピーする。失敗したスロットは消費しない。
3. barrier 後に `tail += 1` を相手側へ書く（posted）。

`reject` の読み手は `head - tail` が深さを超えていれば `Corrupt` を返す（書き手が `tail` を越えることはないので、壊れた添字）。

まとめて送る・受け取る（`push_slice` / `pop_into`、`reject`）: 手順 2 を複数スロットについて行ってから、barrier と `head`（または `tail`）の公開を 1 回だけ行う。
相手からは一度に n 件が見える。`push_slice` は書けた件数を返し、足りない分は `dropped` に数えない（呼び手がまだ持っている）。
`overwrite` のリングでは `pop_into` は 1 件ずつ（`Lost(n)` を失わないため）。途中のスロットの検査に失敗したときの扱いは側で違う:

- `rp1_proto::shm::RingRx::pop_into`（RP1 側が使う）: 正しい先頭部分があればその件数を返して `tail` をそこまで進め、誤りは返さない。
  失敗したスロットは `tail` に残るので、次の呼び出しで検査をやり直し、まだ失敗していれば誤りを返す。件数と誤りの両方が要るなら `pop_into_report`。
- `rp1_linux::RingRx::try_recv_into` / `recv_into`: 先頭部分を出力に書いて `tail` を進めたうえで、同じ呼び出しで誤りを返すことがある
  （その件数は失われる）。両方が要る呼び手は `try_recv_into_report` を使う。読み出し中にセッションが失効した場合、その batch は使えない（件数 0 と誤り）。

`overwrite` のときの違い:

- STATIC: 書き手は `tail` を見ず、flags bit0 を立てて barrier → payload と `seq=head` → barrier → flags を 0 → barrier → head を公開する。
  `u32::MAX` も有効な連番なので、書き込み中の印には使わない。
- 読み手は `head-tail > depth` なら `Lost(head-tail-depth)` とともに `tail=head-depth` へ進む。
  `head`・`tail` は上位語（`head_hi`・`tail_hi`）と合わせた 64 bit で比べる。書き手は止まった読み手に制限されないので、
  32 bit だけでは読み手の停止中に `2^32` 件進むと `head == tail` になり、残っているスロットも `Lost` も見えなくなる。
  書き手は `head` が 0 に回ったとき、`head` の後に barrier を挟んで `head_hi` を書く。読み手は `head_hi` → barrier → `head` → barrier →
  `head_hi` の順に読むので、新しい `head_hi` を見たなら `head` も新しい。2 回の `head_hi` が違えば、2 つの読みの間に `head` が回ったので
  （古い `head_hi` と回った後の `head` の組は使えない）、もう 1 回だけ同じ順に読み、それも違えば空とみなす（1 回の仕事量は一定）。
  ずれ得るのは「`head` だけ新しい」場合（下位語の読みが回った後の `head` を見て、2 回目の `head_hi` の読みがまだ古い値を見た）で、
  64 bit の `head` は `2^32` 小さい。たいていは差が負になり、空（古い `head` と同じ扱い）とみなす。読み手が一巡以上遅れていると差が正に
  なりうる（下の制限）。
  `Lost` の件数が `u32::MAX` を超える場合は分けて返す（合計は正確）。`reject` は書き手が `tail` で止まるので上位語を使わない（常に 0）。
  コピーの前に seq と flags を読み、コピーの後は flags → barrier → seq の順に読み直して、flags=0・seq=tail・len が両方一致した場合だけ返す。
  読み直しの順序に意味がある: 書き手の最後の store は flags を 0 に戻す store で、その前に payload と seq を書く。
  コピーが新しい payload を 1 語でも見たなら、読み直しの flags は `BUSY` か、0 なら次に読む seq はもう新しい。
  seq を先に読むと、その後に書き手が seq と flags を書き終えた場合に、古い seq と 0 の flags の組み合わせで混ざった payload を受理してしまう
  （ホスト試験 `overwrite_pop_never_returns_a_torn_payload` が書き手の store と読み手の load のすべての交互順を確かめる。STATIC）。
  `pop` は 1 回で終わり、待たない（1 回の仕事量は一定）。それ以外の場合は、見たヘッダーの後に barrier を挟んで `head` を読み直し、その値で決める:
  - 読み直した `head` で `head-tail > depth` なら、スロットの seq を見ずに上と同じ一括の `Lost` にする（読み手が長く止まっていた間に
    seq の 32 bit が意味を失っている場合も、件数は新しい `head` から数える）。
  - 読み直した 64 bit の `head` が最初より小さい（上位語と下位語のずれ）なら、上と同じく空とみなし、何も消費しない。
  - `len`（flags を除いた長さ）が型と違えば `Corrupt`。
  - 書き手は index `i` のスロットを、同じ経路で `head = i` を公開した後に書き始める（§2.4 の posted 書き込みの順序）。
    よって残りが `depth` 以下のとき `tail` のスロットを取れるのは index `tail+depth` だけで、それは `head-tail == depth` のときに限る。
    そのときヘッダーが「`BUSY` で seq=tail」（まだ seq を書いていない）か「seq=tail+depth」なら `tail` の値は失われているので、
    `head` に表れるのを待たずに `Lost(1)` で 1 つ進める（合計は `head` が追い付いた後も正確。下の制限を除く）。
  - それ以外（前の周回、別のスロットの番号、`head` から見てまだ始まり得ない周回や `BUSY`）は書き手が作らない状態で `Corrupt`。
  `Lost` は回復できる通知で、`tail` は進んでいる。`Corrupt` は `tail` を進めないので、スロットが直らない限り
  次の呼び出しも同じ誤りを返し、その間リングは ready のまま見える（呼び手は誤りとして扱う）。STATIC（ホスト試験）。

**DOC・overwrite の遅れの上限。** 遅れは書き手の論理 `head` から読み手が次に読む index を引いた件数で、
push は `head` の下位語を書いた時点から数える。`pop` の呼び出し全体で遅れが `2^32` 件未満なら、
誤った値や同じメッセージを二度返すことはなく、`Lost` の合計も正確になる。空という結果は既に古いことがある。

それ以上遅れていても通常は `Lost` を返して追い付く。ただし、`2^32` 件の境界で `head` の下位語と上位語の書き込みの間を読んだ場合と、
1 回の `pop` 中に書き手が約 `2^32` 件進んだ場合は、誤った値や重複、誤った損失数を返し得る。読み手はどちらも検出できない。
読み手を閉じて開き直しても `tail` は残り、遅れは減らない。リスクを許容できなければ遅れを `2^32` 件未満に保つか、
リンクを再起動する（1.0 ではシステムを再起動する）。
STATIC（ホスト試験）。遅れが最大 `2^32 - 1` 件で境界をまたぐ場合と、1〜3 周遅れで呼び出し中に境界をまたがない場合を確認。実機では未確認。
`data+8`〜`data+63` は引き続き予約 0。

**途中で終了した場合。** `tail` が `2^32` 件の境界をまたぎ、`tail` を公開した後に `tail_hi` を公開する前に読み手が終了すると、再 attach 時に誤って `Lost` を返すことがある。
  書き手の側も同じで、上の一時的な読みと違い状態として残る: `head` が `2^32` の境界をまたぐ push で下位語 0 を公開した後、
  `head_hi` を公開する前に書き手が終了すると（RP1 の停止、Linux の書き手の kill）、制御語には古い `head_hi` と下位語 0 が残る。
  同じセッションで次の書き手が attach するとこの値をそのまま取り込むので、64 bit の `head` は本当より `2^32` 小さい。
  読み手には距離が負に見えて空とみなすため、その後に公開された値は誤りも `Lost` も無く配送されず、
  読み手が読む 64 bit の `head` が読み手の `tail` を越えるまで（遅くとも次に `head_hi` が進むまで）続く。
  大きく遅れた読み手は、その後の周の値を古い番号のまま `Lost` 無しで受け取りうる。下位語から上位語を推測して直すことはできない（同じ下位語の正しい状態と区別できない）。
  直るのは新しいセッションだけ: link の開始が、宣言した DDR の写像と ring の link ページ SRAM の部分を初期化する（RP1 の再起動）。直すには `head` と `head_hi` を
  一貫して公開する印が要る（wire の変更、版を上げる作業で扱う）。STATIC（コードの読み）、実機で未観測。

### 2.4 順序の根拠と未確認点

- RP1 → Linux: M3 の posted 書き込み（スロット → head）は同じ outbound 窓を順に通る。PCIe は posted 書き込みの順序を保つ（DOC）。
  ただし通知（MSI-X など別経路）が書き込みより先に着く恐れがあるので、通知の前に同じ窓へ 1 回読み出しをして到達を確定する
  （既存の SHM 契約: payload → barrier → 同じ窓の読み出し → barrier → 通知、HW 実績あり）。
- Linux → RP1: Linux の BAR2 への書き込みは Device 属性で発行順。M3 はローカル SRAM を読む。
- 未確認（TODO）: M3 の outbound 窓が Normal 属性の領域（0x8000_0000..）にあることで、M3 側の書き込みが並べ替えられないか。

### 2.5 名前付き channel と RPC（STATIC）

`<name>-dn` は Linux → RP1、`<name>-up` は RP1 → Linux。どちらも `reader-local` と
`reject` を使う。Linux は up、dn の順に UIO をロックする。channel は両端点を `split` できる。

IRQ の名前付き channel では、受信側が `tail` を公開して credit ticket を通知する
（§3.5）。満杯で待機する書き手は credit の通知で処理を再開する。

RPC は同じ深さの 2 本を使う。ファームの `Server::serve` は要求順に 1 件ずつ応答する。
応答枠は要求を取る前に確保するが、応答の publish は窓とセッションを確かめるので、要求を消費した後に失敗しうる。
また、応答の push の後の通常の通知でセッションの喪失が分かることもある（パルスは出ない。応答の store が失われた窓へ向かった
かもしれないので、届いたかは分からない）。
どちらでも、その呼び出しは原因（`LinkLost` など）を返して drain を止め、以後の要求を取らない。
この `Server` は使えなくなり、以後の `serve` は `ReplyFailed` を返す（RP1 を読み込み直し、端点を開き直す）。
直接 RPC の要求が求めた通知は drain の後に送る。そこでセッションの喪失が分かったときは `LinkLost` を返してパルスを出さず、
`Server` に失敗を記録しないので、以後の呼び出しも `LinkLost` を返す。
Linux がまだ arm していない（`RX_WAIT` が偶数）ときは送るものがなく、セッションも確かめない（ISRAM の serve 経路に
確認を置かないため）。応答の push の後に失われたセッションは、次の呼び出しが `LinkLost` で返す。
この `Server` を含む待機（`wait_any` など）は、タイマーの受付の後に走査がこの `Server` に達したとき `WaitError::Link(ReplyFailed)` を返す。
期限切れやアラーム不可のタイマーエラー、先に走査した端点のエラーはそれより先に返る。Linux の `Client::call` は
送信時の `dn.head` と受信時の `up.tail` を比較する。未回収数 `dn.head.wrapping_sub(up.tail)`
を深さ以下に抑えるので、処理中の要求にも応答の空きがある。再 open では共有の添字を読む。

RP1 側の 1 回の処理は最大 8 件（`max` は 1..=8 に丸める）。どちらも、要求を消費する前に返信の空き（push の結果ではなく
空きの確認）を予約する:

- `Channel::respond`: 返信の空きを予約する。空きが 0 なら、IRQ の返信リングでは credit を arm して `tail` を読み直す（§3.5）。
  それでも 0 なら要求の RX 待ちを取り消して `Idle` を返す（次は credit の通知で再開する）。空きがあれば、その件数まで要求を処理する。
  明示 `poll` のリングは credit を持たず、空きを読み直すだけ。
- `Server::serve`（RPC）: credit を持たない。Linux の client が未回収の要求ごとに返信の枠を空けておく
  （未回収数が深さに達したら `Busy`）ので、同じ深さの返信リングは通常満杯にならない。空きが 0 なら要求の RX ticket を
  arm し直し、要求があれば予約をやり直す。それでも 0 なら `Idle`。RP1 は要求を読み終えても credit を公開しない。返信の通知は §3.6。

Linux の `Client`:

- `call(req, timeout)` / `call_until(req, end)`: 締切は送信と受信に共通。締切を過ぎていれば何も送らずに `Timeout`
  （listener を他の待機が持っていても `Busy` より先）。
  IRQ の call（`RPC_REPLY_WAKE` の直接 RPC と、未合意時の RX ticket の待ちの両方）は、listener を他の待機
  （外部の `WaitSet` など）が持っていれば、要求を送らずに `Busy` を返す。送った要求を `Busy` と報告すると、
  RP1 はその要求を実行し、呼び手の再試行で同じ要求が 2 回実行されるため（STATIC、ホスト試験）。
  返信を待たずに 1 件送るのは `post(req)`（空きが無ければ `Busy`）。
- `call_until(req, end)`: 絶対期限。期限時に返信が見えていれば、IRQ の count が届いていなくても返す（`NotifyLost` は返さない）。
- 後続の call は期限切れの応答を回収して捨てる。期限切れの要求も処理されることがあるため、自動で再送しない。
  停止・panic・fault を観測すると `PeerDown` を返す。

## 3. 通知

| 向き | 方法 |
|---|---|
| Linux → RP1 | BAR1 の `PROCn_INTF` force → 受け手のコアの `IO_BANK0`（§3.2） |
| Linux → proc0 | mailbox（SYSCFG PROC_EVENTS）。ch0 は SCMI が使うので ch1 以降。端点の通知には使わない |
| RP1 → Linux | vector owner（`host_irq = true` のコア、1 つだけ）が MSI-X vector 29（TIMER アラーム 3）の TEST をパルス → `rp1:irq` UIO（§3.1）。hwirq58 は rp1-mailbox/SCMI が専有したまま |
| どちらでも | 通知なし（`notify = "poll"`）。受け手がポーリング |

`notify = "irq"` が既定。明示した `notify = "poll"` は通知を送らない。
IRQ リングの待機と公開は RX・credit ticket（§3.3）で対応付ける。通常のリングの公開と credit は、待機側が新しい ticket を
arm しているときだけ通知する。例外は §3.3 の末尾。

### 3.1 RP1 → Linux

vector owner が MSI-X vector 29 をパルスし、Linux の排他的な `rp1:irq` listener が
受ける。TIMER ALARM3 のハードウェア要因は owner がマスクしてクリアし、同じ vector に
混ざらないようにする。待機側は count を取り込んでから元の期限で再確認する（§3.4）。

MSI-X vector 29 の owner は 1 コア。`rp1-to-linux` ring で `notify = "irq"`
を宣言できるのは owner のコアだけ。別コアからこの vector を使うには owner への通知が必要になる。

Raspberry Pi OS（2026-04-21 版）の bcm2712 系 DTB 8 個と overlay 363 個を調べた範囲では、
RP1 の MSI-X vector 26〜29 に利用者は無い（STATIC、2026-11-26）。overlay 6 個にあった 26・27 は
`interrupt-parent = <&gpio>` の GPIO 番号。

### 3.2 Linux → RP1

Linux は BAR1 の SET で対象コアの `PROCn_INTF` force を立てる。
`IO_BANK0` の ISR が CLR と readback を済ませて SEV し、スレッドが端点を処理する。
同じドアベルを使うリングをすべて確認する。予算を使い切った場合は残りの処理を
続けるか、ドアベルを再度 force する。IRQ の受信と credit の公開はスレッドで行う。

**STATIC・GPIO ページへのアクセス。** 1.0 で Linux とメモリを共有するファームは、全端点が poll でも
起動に実ピンを使う。既定の udev 規則（0660）では `rp1` グループが `rp1:doorbell` 経由で IO_BANK0 の 16 KiB 全体を読み書きできる。
権限はドアベルの bit に限定されない。

**HYP・root だけに許す構成。** Linux → RP1 の ring と RPC をすべて `notify = "poll"` とし、
RP1 → Linux の ring は poll または overwrite にする。IRQ の reject ring では Linux が credit を返すためにもドアベルが要る。
グループにアクセスを許す前に `rp1:doorbell` のデバイスノードを root 所有、0600 とし、root が起動時に一度
`Firmware::wait_ready` で Ready を確認して終了する。その後グループのプロセスが同じ世代に参加する。
Ready への参加ではドアベルを開かない。明示的な `Wait::Poll` でも相手への credit 通知は省けない。起動前のプロセスや IRQ の reject ring には使えない。

### 3.3 Ring と ticket

128 B の制御部と slot の位置は §2 と同じ。各語は aligned LE `u32`。表は各部の先頭からの位置（`rp1_proto::shm::wake`）。

| 用途 | arm（待機側） | seq（通知側） | ACK（待機側） |
|---|---|---|---|
| RX | `ctrl+64`（読み手） | `data+68`（書き手） | `ctrl+68`（読み手） |
| credit（reject） | `data+72`（書き手） | `ctrl+72`（読み手） | `data+76`（書き手） |
| RPC reply head | `ctrl+76 RPC_WAIT_HEAD`（読み手） | RX と共用 | RX と共用 |

1. 待機側は次の奇数を arm し、同じアドレスの readback を済ませてから条件を再確認する。この readback は arm を
   flush する（後続の読み出しを arm の後に順序付ける）ためのもので、読んだ値は照合しない。端点の最初の arm
   （RP1 の open、`Waiter::arm_with_verified_readback`）だけは、読んだ値が書いた値と一致することも確かめる（verify）。
2. 通知側は data/tail/terminal の commit を同じ窓の readback で完了し、arm を読む。新しい
   奇数なら `seq = arm` を commit し、同じアドレスを readback してから pulse する。
3. 待機側は現在の arm と一致する seq を観測したときだけ ACK できる。同じアドレスを
   readback する。取消しは `arm + 1` を commit/readback する。現在の arm 以外の seq/ACK
   は効力を持たない。待機側は shared vector の起床ごとに全条件を再確認する。
   条件が ready でないのに seq が現在の arm に等しい（データを見ずに ticket が使われた: 空のバッチや
   `flush`、wrap 途中の overwrite の head）なら、次の奇数を arm し直して条件をもう一度確認してから眠る。
   そうしないと、通知側は次の commit でも同じ seq を見て pulse しない（STATIC、ホスト試験）。
   lab の hook で ticket を使わせた場合の再 arm は実機でも確かめた: Linux の待ち（HW · 2026-12-09、`lab/ticket-rearm`）、
   RP1 の `RingRx::wait` と `wait_any` の受信・返信 credit（HW · 2026-12-10、`lab/unobserved-hw`）。
   通知側は seq を commit してから pulse するので、使われた seq は count・イベントより先に見えうるが後には
   ならない。そこでこの確認（使われた ticket の検査）は、条件が ready でない走査のうち、新しい起床
   （Linux は IRQ count、RP1 はドアベルのイベント。RP1 では arm 直後の最初の probe でもありうる）を
   伴うものと、期限の最後の走査だけで行う。RP1 の `wait_any` は加えて最初の probe で必ず行う（呼び出しの前の
   drain や `respond` が arm した ticket は、その count が入口の前に記録済みのことがある）。眠る前の走査や、データの見える走査ではこの検査をしない
   （ACK は従来どおり seq を読む）。データを見ずに ticket が使われ、その通知が失われた場合、待機側が
   それを知るのは期限（最後の走査・`NotifyLost`）であって、それより早くはない。
   Linux の RPC は ready を確認して即座に解除するとき、同じ BAR2 制御窓に ACK → arm
   の順で公開し、最後の arm の readback で両方を完了できる。
4. arm は `0xffff_fffd` から `1` へ回り、現在の seq と直近の ACK に等しい候補を飛ばす。
   同じ世代の reopen は保持した arm から進む。通知側は arm の取得から seq の commit までに
   その待機側が `2^31 - 3` 回の新規 arm を行う前に完了する。通知側が停止している間は seq が
   固定され、ACK は保持値かその seq のみを採れるため、最大 2 候補を飛ばしてもこの範囲で
   arm は再利用されない。
5. 同じ世代で通知側を引き継ぐときは、旧 writer を停止・排出する。
   現在の奇数 arm に対し `seq == arm && ack != arm` なら、引継ぎ時に一度 recovery kick する。

   **STATIC、ホスト試験。** Linux の端点は open のたびに、条件が ready かどうかによらずこの検査を行う
   （TX ring はリングが空でも、credit を返す RX ring は満杯でも）。seq の commit とドアベルの間で終わった client の
   仕事は、RP1 が既に消費・補充し、その ticket を arm して眠っていることがある。その状態では次の commit も
   ticket が使用済みと見てドアベルを鳴らさない。kick は seq を変えない。使われていない ticket なら、
   残った仕事（TX は未読、RX は空き）があるときだけ通常の公開を行う。前の client のドアベルが既に届いていても、
   余分な kick は害がない: force は level で、RP1 は読み戻しで解除してからイベントを数え、使われた ticket を新しい
   ticket に置き換えて条件を再確認する（手順 3）。余分な割り込みが 1 回増えうるだけで、メッセージは増減しない。

link page の mailbox（§4.1）の `WAIT` / `SEQ` / `ACK` も同じ手順の ticket で、boot epoch に属する。
vector owner は起動の結果をこれで Linux に知らせる。

ticket を介さない通知と注意点:

- ticket の seq を commit しても配送の証明にはならない。RP1 の pulse が失敗したら通知は保留され、
  `Server::retry_notification` / `Channel::retry_credit`（vector owner から）で再送できる（失敗数は `pulse_failures` などで読める）。
- RPC の要求（`RPC_REPLY_WAKE` 合意時）: Linux は要求を書くたびに RP1 のドアベルを force する。RX ticket は使わない。
  締切を過ぎた `call`（zero-timeout を含む）は要求を書かず force もしない（§2.5）。待たずに要求を送るのは `post`。
- RPC の再 open: 返信リングは 1 つの client が専有する。IRQ 待ちの直接 RPC の open は抜けた client が残した返信の arm を取り消す（`arm + 1`）。
  未処理の要求が残っていればドアベルを force する。ticket 付きリングの再 open では、使われて ACK のない ticket があれば recovery kick を送る（手順 5）。
- 終端状態の中継: vector owner は起動後と、眠る前の各イベントで `TerminalRelay::relay`（または
  `VectorOwner::pulse_terminals`）を呼ぶ。新しい終端（panic・fault・stop）を見つけたら mailbox の ticket を公開し、
  Linux の arm がなくても vector をパルスする。パルスに失敗した終端は次の呼び出しで再び対象になる。`TerminalRelay` は
  owner を包み、失敗を `failures` に数え、最初の失敗だけ呼び出し側の closure（ログなど）に渡す。新しい終端がない呼び出しは
  2 つの status block を読むだけで、常に呼び出し元へインライン展開されるので呼び出し元と同じ場所（`#[isram]` ループなら
  自動配置の有無によらず ISRAM）で走る。新しい終端があると cold 関数が ticket を公開し、ISRAM にあるパルス処理を呼ぶ。
  失敗の計数も cold 関数で行う。CI は ELF を 2 つの方法で検査する（STATIC）。`lab/check-terminal-relay.py` は、
  `pulse_new_terminals` を呼ぶ ISRAM の関数があること、その関数が名前を挙げた relay の hot なコード
  （`status::terminal`・`observed_epochs`・`pulse_terminals`・`TerminalRelay::relay`・`Probe::report`）を ISRAM の外へ
  呼ばないこと、`pulse_new_terminals` を守る条件分岐が少なくとも 1 つあり、そのそれぞれでエポックが等しい側の辺から、
  ISRAM の外も cold 関数も呼ばずにループへ戻る（または `wfe` に達する）経路が少なくとも 1 本あることを確かめる。
  等しい側のすべての経路を調べるのではないので、別の経路にある ISRAM の外への呼び出しは見ない。
  `cargo rp1 check <elf> --hot-exits 0` は、ISRAM の関数内のループの完了した毎回の反復で ISRAM の外へ出る呼び出しが
  無いことを確かめる（条件付きの呼び出しは数えない。規則は [build.md](build.md#hot-exit-の検査)）。owner を直接使うループ（`ready` / `pulse`）は
  `owner_mut` で取り出す。使い方は `examples/dual-core/src/main.rs` の `serve`。

### 3.4 Linux のデータ待ち

**STATIC.** IRQ を待つ Linux session は `rp1:irq` を排他 `flock` と
`O_NONBLOCK` で開き、初回に 4 byte の `write(1)` を行う。listener は排他なので、IRQ 端点の受信は 1 つのプロセスにまとめる。
WaitSet は対象の端点（RX のデータ、または credit の空き）の ticket と link ticket を arm/readback し、世代・終端・全端点の
条件を再確認してから元の絶対期限まで `ppoll` する。IRQ の待ちは周期的な再確認をしない（明示 `poll` のリングだけが一定間隔で確かめる）。
最初の走査で条件が既に成り立っていれば、count を待たずに ready を返す。
`RPC_REPLY_WAKE` 未合意時の IRQ RPC は RX ticket を arm して再走査し、返信がなければ mailbox ticket を arm して
再確認してから待つ。
4 byte の count を受けたら `write(1)` を完了してから再走査する。空振りでは同じ期限を使う。ticket は
同じものを使うが、使われた ticket（上記の手順 3）は新しい ticket に置き換える。
取消し時はその WaitSet の ticket を解除する。

**セッション喪失後の待ちの終え方**（STATIC、ホスト試験）: 待ちの結果がセッションを失効させるもの（切断・再起動・supervisor
による失効。`PeerDown(LinkDown)`・`Restarted`・`Supervisor`。コアの status block が全 1 に読めた場合を含む）なら、待ちは
ticket に書かずに終わる（取消しも ACK もしない）。BAR2 が無いか、その語は次の boot のものなので。listener などホストの
状態だけを返す。残った arm を次の open が取り消すのは、IRQ 待ちで開く直接 RPC だけ（§3.3 の再 open）。ほかは次の arm が
置き換え、`Wait::Poll` のセッションは残したままにする。まだ有効なセッションでのコアの終端
（`PeerDown(Terminal)`）はこれに当たらず、通常どおり取り消す。この規則は WaitSet、起動待ちの mailbox ticket、
直接 RPC の reply ticket（§3.6）に共通。

期限時も最初に未読 count を取り込む。可視の終端、世代の無効化、確認した PCIe
断は `PeerDown`。count がなく ready を発見した場合は `late` を加算する。
最初の走査が期限前でも、arm の途中で期限を過ぎることがある。arm の後の走査が期限以後に始まるなら、それを期限の
最後の走査として扱う: count を取り込み、使われた ticket を検査し、count なしで見えたデータは下の表のとおり
（`NotifyLost` など）、何も無ければ `Timeout`。期限以後に始まった arm 後の走査は `Armed` を返さない（STATIC、ホスト試験）。
期限の前に始まった走査が期限をまたいで終わった場合は `Armed` を返しうる。そのときも元の期限で poll すれば、次の `dispatch` が
期限の最後の走査を行う（外部の poll ループは `Armed` を期限後にも受け取りうる）。

期限時の扱いは待ち方で分かれる:

待ちは 1 つの決まりに従う。`_until` で終わる呼び出しは絶対期限 `end: Instant` を取り、同じ名前から `_until` を除いた呼び出しは
`timeout: Duration` を取って `now + timeout` までの `_until` と同じに振る舞う（戻り値も同じ）。期限までに条件が成り立たなければ
どちらも `Err(Timeout)`。期限の無い待ちは無い。

| 呼び出し | 期限で条件が成り立たない | 期限で ready だが count が無い |
|---|---|---|
| `RingRx::wait` / `wait_until`、`Firmware::wait_any` / `wait_any_until`、`WaitSet::wait` / `wait_until`、IRQ の `RingTx::wait_writable` / `wait_writable_until` | `Err(Timeout)` | arm した後の期限の走査なら `Err(NotifyLost)`（データ・空きは残る） |
| `RingTx::send_until` | `Err(Timeout)`。空きの通知が届いたが期限を過ぎていた場合も `Timeout` で、値は送らない | arm した後の期限の走査で空きが見えたなら `Err(NotifyLost)`。値は送らない（RP1 の `send_until` も同じ） |
| `RingRx::recv` / `recv_until`、`recv_into` / `recv_into_until` | `Err(Timeout)` | データを返す |
| `Client::call` / `call_until` | `Err(Timeout)` | 返信を返す |
| 明示 `poll` のリングの待ち | 同上 | count を使わないので `NotifyLost` は無い |
| `Firmware::wait_ready` / `wait_ready_until` | `Err(Timeout)` | §4.1 |

外部の poll ループは `WaitSet::prepare(end)` で準備し（すでに ready ならそこで返る）、`as_fd` を poll して `dispatch` を呼ぶ。
`send_until` は、空きが無ければすぐ `Full` を返す `send` に期限を付けたもの（`send` は期限を取らない）。

count が期限後に届く場合もある。進捗が見えない場合は `Timeout`。owner が終端を書かずに停止した
場合も含む。有限時間での停止検知には `Monitor` の heartbeat または独立 supervisor を使う。
既知の再起動は host の旧 session と writer を明示的に破棄する。
boot epoch が数値として再出現する場合、この識別には運用側での失効と排出が必要になる。
owner の panic/fault から期限より早く起床するには独立した supervisor が必要。
`WaitSet::prepare(end)` の後、`WaitSet` の fd（`as_fd`）と独立した監督 fd を同じ元の期限で一緒に poll し、
link の fd の起床は `dispatch(revents)` に渡す。監督側で切断を確認したら（両方の fd が ready なら先に）
`dispatch_supervisor` を呼ぶ。これは BAR2 を読まずに、その session を
`PeerDown(Supervisor)` で失効させる。再接続は旧 writer の停止・排出を確認してから行う。

### 3.5 Full と credit

**STATIC.** `CREDIT_WAKE`（bit 2）を合意した IRQ reject ring では、書き手が
Full を観測したときだけ credit を arm し、readback の後に tail を読み直す。
読み手は tail を進めた後、同じ窓の readback を済ませてから arm を読み、
新しい奇数 ticket があれば credit seq を公開して通知する。

| ring | tail と seq の readback | 通知 |
|---|---|---|
| RP1 → Linux | Linux の BAR2 SRAM | RP1 の data doorbell |
| Linux → RP1 | RP1 の outbound DDR | owner の MSI-X 29 |

Linux は `RingTx::wait_writable_until(end)` または `send_until(&value, end)` で待つ。
RX と credit は同じ listener と `WaitSet` を使う。RP1 の単独 wait は core-local
`WaitContext` と絶対期限を借りる。明示 poll と overwrite ring、RPC の両リング（§2.5）は credit を使わない。

### 3.6 RPC の返信通知

**STATIC.** `RPC_REPLY_WAKE`（bit 3）を合意した IRQ RPC では、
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
arm した reply ticket の取消し（`arm + 1`）は BAR2 への書き込みなので、窓が生きているときだけ行う。
返信か `Timeout` で終わる呼出しは、直前に窓・ヘッダー・コアを確かめているのでそのまま取り消す。その確認で
セッションの失効が分かった呼出しは、§3.4 の「セッション喪失後の待ちの終え方」に従って取り消さない。それ以外の
誤り（壊れた返信など）はその確認を伴わないので、先に窓を確かめ直し、失われていれば取り消さずにその誤りを返す
（STATIC、ホスト試験）。

往復時間の内訳と、返信を取得する位置による約 3.1 µs の段差は [Link RPC round-trip evidence](evidence/link-rtt.md) にまとめている。

要求の force は次の要求の BAR2 readback で返信 tail の公開を完了してから行う。期限後に届いた返信は次の呼出しで
順に回収し、期限切れの request を再送しない。

## 4. セッション

`Firmware::open` で NOTE とハンドオフを照合し、`wait_ready` で起動を要求する。

**STATIC.** ビルドは、宣言に `shm` か `startup_doorbell` があるとき（または lab の配送 fixture のとき）だけ
link-wake の構成を作る。そのとき NOTE は critical TLV `LINK_WAKE`（`0x24`、16 B）を持つ。
mailbox（`0xc0..0xff`）は全構成で起動時にゼロ化される。byte layout は [宣言と NOTE §2.4](declaration-and-note.md#24-link-wake)。

起動には 2 つの時間軸がある:

1. boot の受け入れ（DDR の世代はまだ無い）: Linux は `BOOT_EPOCH`、status の `EPOCH`、`OFFERED_CAPS` を確かめる。
   `OFFERED_CAPS` が NOTE の提供 caps と違うか、`LATCHED_WAKE | STARTUP_WAKE` を含まなければ `Unsupported`。
2. 交渉したセッション: proc0 が要求を受けて DDR 領域を初期化し、`SHM_STATUS` に結果を公開してから、
   Linux は世代と合意した caps で `Session` を開く（§4.2）。

RP1 側の待ち方（[interrupts.md](interrupts.md) の起動の節も参照）:

- `link::enable_on_request(pcie, irq, timeout)`: 要求が来るまでタイマーなしで（WFE で）待ち、要求を受け取ってから
  `timeout` で初期化の期限を新しく計る。
- `link::enable(pcie, irq, context, end)`: 要求待ちと初期化の両方を同じ絶対期限 `end` で縛る。窓の設定前の期限切れは
  呼び出し側だけに `Wait(Timeout)` を返す。

**DOC・起動単位の規則**

- F-1　ローダーは proc0 の起動前に 0x000〜0x047（EPOCH と ABI を含む）をゼロ化し、ハンドオフを magic が最後になる順で書く。
- F-2　`EPOCH` は両コアの状態、mailbox、所有者語、`SHM_GENERATION`、`SHM_STATUS`、`SHM_REQUEST` と宣言領域の初期化単位。
  ローダーと proc0 の `init_epoch` が初期状態に戻し、宣言領域は Ready の前に一度初期化する。使用は Ready 後に限る。
- F-3　将来ローダーなしで再初期化する間は奇数とし、Linux が動作中なら byte 0 を排他で保持する。ABI が変わっても前の値に続く偶数へ進め、
  0 と 2 は再利用しない。桁あふれの前に全体を再ロードする。窓喪失の記録は消さない。
- F-4　ローダー起動後の最初の偶数は 2。1.0 の Linux は整合した別の偶数なら書き込み権の取得も Ready への参加も `TakeoverUnproven` で拒む。
  状態の読み出しは可能。既存の handle で epoch が変われば `PeerDown(Restarted)`。古い mapping や posted 書き込みの排出は別途必要（§4.2）。

### 4.1 Link SRAM mailbox と起動

各語は aligned LE `u32` で、初期化後は単一 writer（`rp1_proto::wake::mailbox`）。proc0 の `rp1-rt::status` 初期化は
全構成で `0x48..0x200`（末尾を含まない）をゼロ化する。proc0 は提供 caps を書いてから `BOOT_EPOCH` を公開する。
`BOOT_EPOCH` は status の `EPOCH` のコピーで、mailbox と提供 caps の公開を示す。
proc0 は PCIe の初期化前に mailbox を公開する。

| Offset | 語 | 書く側 | 公開の印 |
|---|---|---|---|
| `0x20` | `SHM_REQUEST` | Linux | 同じ語を readback |
| `0xc0` | `BOOT_EPOCH` | proc0 | `BOOT_EPOCH` |
| `0xc4` | `OFFERED_CAPS` | proc0 | `BOOT_EPOCH` |
| `0xc8..0xd3` | 予約 0 | proc0 (初期化) | — |
| `0xd4` | `ACCEPTED_CAPS` | proc0 | `SHM_STATUS`（`0x1c`） |
| `0xd8` | 予約 0 | proc0 (初期化) | — |
| `0xdc` | `WAIT` (arm) | Linux | 同じ語を readback |
| `0xe0` | `SEQ` | vector owner | 同じ語を readback、次いで pulse |
| `0xe4` | `ACK` | Linux | 同じ語を readback |
| `0xe8..0xff` | 予約 0 | proc0 (初期化) | — |

caps（`rp1_proto::wake`）: bit 0 `LATCHED_WAKE`、bit 1 `STARTUP_WAKE`、bit 2 `CREDIT_WAKE`（§3.5）、bit 3 `RPC_REPLY_WAKE`（§3.6）。

- 提供（`OFFERED_CAPS`、NOTE と同じ値）: bit 0・3、`startup_doorbell` があれば bit 1、credit を使うリングがあれば bit 2。
- R-0　`SHM_REQUEST = 0x5251_0000 | caps`。下位 16 bit は必須と希望の和集合。Linux は NOTE の必須 caps と bit 0・1 に、
  提供されていれば bit 3 を加える。0 は要求なし。別のタグは要求とみなさない。
- R-1　proc0 はこの語を一度だけ読み、タグ違い、提供外の bit、必須 bit の欠落は無応答のまま無視する。
  `enable` は同じ期限まで、`enable_on_request` は WFE で待ち続ける。force は CLR/readback して SEV する。
- R-2　窓の設定の最初の書き込みまでは `Timeout`、`NotReady` で何も公開しない。窓喪失と detector 異常を優先する。
  要求を残し、次の `enable` は新しい期限で眠る前に確認する。再度の force は要らない。
- R-3　書き込み開始後の失敗はその boot の最終結果。設定の readback 不一致を含む。Ready と同じ手順で公開、通知する。
- R-4　Linux は `rp1:link` の OFD lock の byte 0 を共有し、起動要求には byte 1 を排他で取る。競合中は結果と絶対期限を再確認する。
  最終結果があれば新しい要求は書かない。Ready への参加は必須 caps が `ACCEPTED_CAPS` の部分集合であるときだけ許す。
  差し替え直前の要求が受理されても同じ規則を使う。status が 0 なら前の語にかかわらず自分の要求を 1 回で書き、
  readback、boot と窓と status の再確認の後、まだ 0 なら proc0 のドアベルを鳴らして同じバンクで readback する。

**STATIC。** 既定の `Wait::Irq` は byte 3 を排他で取り listener を有効化し、要求を書く前に `WAIT` を arm/readback して
結果と期限を再確認する。通知か期限まで眠る。競合は `Busy`。明示した `wait_ready_until_with(end, Wait::Poll)` だけが
起動をポーリングし、byte 3、`WAIT`、`ACK` を使わない。端点もポーリングし、`WaitSet` は `Unsupported`。
相手が眠る経路のドアベルと credit 通知は残す。最初の成功で待ち方が決まり、同じハンドルで別の待ち方を指定すると `Unsupported`。
`LINK_WAKE` の startup pin 0xff は有効な符号だが、1.0 のクライアントは書き込み前に `Unsupported` を返す。

byte k（1、3）の保持者だけが `OWNER[k]`（0x140 + 4k）を書く。取得後に所有者語を読み、EPOCH、ABI、BOOT_EPOCH、
窓、再度の EPOCH と手元の epoch を照合する。0（未使用）か 2（CLEAN）なら 1（DIRTY）を書いて readback してから使用する。
不正値は拒否する。正常終了では書き込みを排出して同じ照合を行い、最後に CLEAN を書いて readback する。
DIRTY は前の保持者が後始末なしで終わった印で、lock を取れたことがその終了を示す。byte 1 も byte 3 も、CLEAN と同じ手順で引き継ぐ。
lock を取れない間は要求を書かず、ドアベルも鳴らさない（前の担当は生きている）。
byte 1 を引き継いだ client は R-4 に従う: status を読み直し、結果があればそれを使い、0 なら自分の要求を書いて鳴らす。
前の担当が要求を書く前に終わっても、書いてから鳴らす前に終わっても同じで、期限でも結果がなければ `Timeout` を返して再試行できる。
この引き継ぎの規則は未凍結。前の保持者の posted 書き込みが後継の書き込みより先に着くことは、実機で確認していない（HYP）。

byte 2 は lease の保持者が排他で取る（§10）。所有者語は無い: 死んだ前任の遅れて着く語は、新しい arm を始めも延ばしもしない（模型 A1・A8）。
同一経路の readback による排出は §2.4 の前提に依存する（HYP）。

| `SHM_STATUS`（`0x1c`） | 意味 | Linux の `wait_ready` が返すもの |
|---|---|---|
| `0` | まだ結果が無い | 待ち続ける。期限で `Timeout` |
| `1` | Ready | 世代。IRQ 待ちで期限の走査で初めて count なしに見つけた場合は `NotifyLost` |
| `0x10` | 窓を失った（PERSTn、IRQ53） | `PeerDown(LinkDown)` |
| `0x14` | 設定開始後の期限切れ | `Timeout` |
| `0x15` | 設定開始後の初期化失敗 | `Startup(Initialization)` |
| その他 | 未定義 | `Protocol(Status { status })` |

結果が出る前でも、`PLAT_PCIE` が DetectorOff か未定義なら `Startup(Initialization)`、
Lost か BAR2 が全 1 なら `PeerDown(LinkDown)` を返す。

proc0 は DDR を readback し、世代と結果、最後に status を SRAM に commit/readback
して SEV する。proc1 が vector owner の場合は専用 force で引き渡し、proc1 は起動時にも
mailbox を確認する。IRQ53 の窓喪失を Ready と起動エラーより優先する。

**STATIC。** 初期化でゼロ化する範囲はヘッダーの 64 KiB マッピング（ヘッダー本体を除く）、
NOTE に宣言した DDR マッピング（パディングを含む）と対応する SRAM 部分。予約全体は ATU に
割り当て、宣言したマッピングの間や末尾にある未公開の部分は初期化対象外とする。

### 4.2 初期化と失効

DDR 領域ヘッダーは §1.3 の 64 B 形式で、offset 8 の版は 0x0204、offset 56 / 60 は boot epoch /
accepted caps（いずれも LE `u32`）。ring ticket は `(boot_epoch, generation)`、
mailbox ticket は boot epoch に属する。新しい boot epoch の世代は 2 から始まり、同じ epoch では未使用の偶数へ進む。
再ロードで epoch が再び 2 になり DDR が残れば世代は 4、6 … と進み得る。世代の再利用が必要になればその boot の DDR 初期化を拒否する。

**STATIC、ホスト試験。同じセッションでの client の交代**: 端点の open は、端点の lock を取った後、最初の index を読む前に
link page の `SHM_GENERATION` をもう一度照合する。変わっていれば `PeerDown(Restarted)`。

**残る限界**: client が異常終了すると、後継の client から見て、直前の batch がもう一度届くことがあり、
終了の直前に枠を解放したメッセージは、処理されないまま失われることがある。実行中だった RPC は、RP1 が実行したかどうか分からない。
順序や重複を区別する必要があれば、メッセージ自身に番号を持たせる。

**前提（コードは確かめない）**: 領域を再利用する前に、前のセッションの writer がすべて止まり、出した posted 書き込みと DMA が
排出されていること。proc0 の起動処理は窓を張り、領域をゼロ化して公開するだけで、古い Linux プロセスの mapping を取り上げたり、
その書き込みが着き終わったことを確かめたりはしない（`HeaderInit::begin` の安全条件）。cold boot で RP1 が reset された場合も、
古い Linux の client は残りうる。再利用を許す前に、起動手順か supervisor が古い client を止めること。

proc0 は新世代の直前の奇数を書いて readback する。その間に全 ring の RX/credit の
arm/seq/ACK をゼロ化して各語を readback し、header を書き、最後に偶数世代を commit/readback
する。Linux は Ready の status、NOTE digest、boot epoch、偶数世代、accepted caps を照合する。
奇数世代、別の世代、別の boot epoch は既存の ring handle を失効させる。Linux ではこれが `PeerDown(Restarted)`、
窓の喪失は `PeerDown(LinkDown)`。Linux の publisher（送信と credit）の確認か seq の readback が失敗したときは、続けて読む
`SHM_STATUS` で分ける: 全ビット 1 か `SHM_WINDOW_LOST` なら `LinkDown`、そうでなければ `Restarted`（readback が全ビット 1 でも、
その後の status が読めれば `Restarted`）。RP1 側（rp1-link の端点）では、どちらも `LinkLost` として返る。

RP1 側の端点がいつ確かめるか（STATIC）: 各呼び出しは入口で窓とセッションを 1 回確かめる。batch の途中
（`RingRx::drain` の callback の合間、`RingTx::push_with` の `fill` の合間、`push_slice`）では確かめない。
そのため、入口の確認の後に失われた窓へ、slot・`head`・`tail` の書き込みが向かうことがある。窓は同じ cold boot の間は
戻らないので、その書き込みは届かないだけで、次のセッションの領域には届かない。その喪失を報告するのは次のとおり:

- `drain` / `respond` / `serve`（doorbell の ticket か credit がある端点）: 同じ呼び出しが喪失を返すかは、batch の後に
  走る段で決まる。credit の公開（`tail` が進んだとき。readback も確かめる）、入口で arm されていた ticket の ACK と取消し、
  空になった ring での新しい arm は、どれも先にセッションを確かめるので、その前に失われた窓は `LinkLost` で返る。
  どの段も走らないのは、credit のない ring（IRQ の overwrite RX など）で入口の ticket が取消し済みのまま batch が `max` を
  使い切ったとき: `Ok(Progress::More)` を返す。また、セッションを確かめた後の arm（RX の arm。`serve` では要求 RX（§2.5）。
  `respond` では応答 credit の arm も）は flush するが verify しない（§3.3 の手順 1）ので、確認と readback の間に
  失われた窓では `Ok(Progress::Idle)` を返す。
  どちらの場合も、喪失は次の呼び出しか、続く待機（`wait_any` など）の走査が `LinkLost` で返す。
  callback に渡した message は、喪失の前に Linux が書いた手元 SRAM の値。
- `drain`（`Poll` で credit なし、または ticket のない直接要求）と `push` / `push_slice` / `push_with`: 入口の後には
  確かめないので、その呼び出しは喪失のないときと同じ結果を返す（`drain` は `Progress`、`push` は `()` か `Full` などの
  ring のエラー、`push_slice` / `push_with` は書いた件数）。喪失は次の呼び出し（`flush` や `send` の通知を含む）が
  `LinkLost` で返す。`Progress` は書き込みを示さない（空の ring の `drain` は `tail` を書かずに `Idle` を返す）。返る件数も
  書き込みを出したことを示すだけで、届いたことは示さない（喪失がなくても posted 書き込みは同じ）。

### 4.3 実機での受け入れ

| 試験 | 結果 | 根拠・次の手段 |
|---|---|---|
| 稼働中の PERSTn 切断 → 15 ms 以内に `PeerDown(LinkDown)`、次の世代へ古い store・ACK が 0 件 | **未実施** | ボード全体の再起動は Linux の観測側も終了させる。root port の unbind はカーネルの teardown 警告を出し、稼働中の BAR2 アクセスは未確認のまま。残る試験には RAM root の台と RP1 だけの安全な reset が要る |

[interrupts.md](interrupts.md) にある unbind 時の IRQ53 の観測（RP1 側の検出器が 1 回入り、窓が Lost になった）は、
この行の Linux 側の検出時間と古いアクセス 0 件を示すものではない。

## 5. block

```
offset 0   u32 seq       SeqLock。奇数 = 書き込み中
offset 4   u32 flags     予約 0
offset 8.. T             8 バイト境界
```

| writer | 書く手順 | 読む手順 |
|---|---|---|
| `rp1` / `linux` | 宣言した側だけが書く。seq を奇数に → T を書く → seq を偶数に（すべて posted、同じ経路なので順序が保たれる） | seq を読む → T をコピー → seq を読む。奇数か変化していたら `Retry`（やり直す） |
| `both` | 両側が同じ SeqLock の書き込み区間（`begin_write` → `commit`）を使う。相手を区間全体で排除するのは呼び手の責任で、そのため `begin_write` は `unsafe`。Linux は `Block::write` を使えず（`SharedBlock`）、`begin_write` を使う | 同左。`Block::raw` は SeqLock なしの読み出し（`BlockReader`）だけを渡す |

- RP1 が `block` を読むのは PCIe の往復になり遅い（「遅くて大きいメモリ」）。大きなデータは RP1 が書き、Linux が読む向きを推奨する。
- Linux 側は uncached（Device 属性）で mmap するので、`rp1-linux` は整列した volatile u32/u64 アクセスだけを使い、生の `&[u8]` を渡さない。
- Linux から書けない block（`writer = "rp1"`）への `write` / `begin_write` / `reclaim` は `ReadOnly`。

奇数の seq は、書き込み区間が開いているか、開いたまま残ったことを示す。Linux の `Block::begin_write` は理由を問わず `Busy` を返す。
値に、死んだ writer の書いた語が混ざっているかもしれず、一部だけを書く新しい区間がそれを正しい値として公開してしまうため。
`writer = "linux"` の block は、値全体を書く `Block::write` で直る。

`writer = "both"` の奇数の seq: seq は誰が区間を開いたかを記録しない。奇数は、相手が書いている最中、Linux の writer が
commit 前に死んだ、RP1 が DMA の停止を証明できずに block を区間のまま残した（fence）、のどれでもありうる。

- `unsafe Block::reclaim` は残った区間を閉じる（seq を偶数に進める）だけで、値は直さない。値は途中まで書かれたままかもしれない。
  呼ぶ前に呼び手が自分で確かめること: 区間を開いた者（CPU でも DMA でも）の書き込みがもう着かないこと、
  RP1 がこの呼び出しの間に区間を開かないこと。Linux の writer が死んだ場合は、その端点の唯一の所有者が終了していて、
  RP1 が区間を持っても fence してもいないことが要る。
- RP1 が reset された場合は `reclaim` は要らない: 古い mapping はセッションの検査で失敗し、新しいセッションでは起動処理が
  宣言した領域を初期化し直している。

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

- payload の型は `#[derive(rp1_proto::Message)]`: generic でない `#[repr(C)]` の struct、パディング無し、どのビット列も有効
  （`bool` や参照を持たない）。Rust の enum は derive が拒否する。wire 上の列挙は整数のフィールドにし、値の検査は
  受け取った側のアプリケーションが行う。転送は長さと seq しか検査しない（§2.3）ので、整数フィールドの意味の検査は自動では行われない。
- STATIC: Linux で端点を開くとき、各方向の型 ID とサイズを NOTE と照合する。型 ID は取り違えを検出するための値で、認証には使えない。
- STATIC: 型 ID は 64 bit。乗算は 2^64 を法とし、P = `0x100000001b3`。
  H は `0xcbf29ce484222325` から各バイト b について `(h XOR b) * P` を繰り返す FNV-1a。
  `mix(h,x) = (h * P) XOR x` とする。スカラーは Rust の綴り
  （`u8`, `i8`, `u16`, `i16`, `u32`, `i32`, `u64`, `i64`, `f32`, `f64`）の H、
  配列は `mix(要素の型 ID, 要素数)`。型エイリアスは元の型と同じ。
- STATIC: struct は `H(名前) XOR バイト数` から宣言順に各フィールドの型 ID、バイトオフセットを順に mix する。
  `#[message(name = "acme.Target.v1")]` の名前は空でない UTF-8 そのもの（大文字小文字を区別、正規化も終端 NUL の追加もしない）。
  省略時は従来の `module_path!()::型名`。移動前の完全なパスを入れ子も含めて明記すれば従来の ID を保てる。
  フィールド名は計算に入らない。同じ型同士の入れ替えや単位の変更など意味が変わるときは名前の版を上げ、両端を更新する。
- STATIC: [C11 ヘッダ](c-client.md#generate-message-declarations) の型 ID は Rust と同じ定数。
  C 側の試験は別に実装した H と mix、`sizeof`、`offsetof` で再計算し、固定値と照合する。
- エンディアンは両側リトルエンディアン（固定）。

## 7. エラー

エラーは型ごとに分かれ、各 variant の意味と対処は 1 つ。

`rp1_proto::shm::Error`（リング・block・latest。両側で共通。rp1-link は `rp1_link::Error` として再公開）:

| エラー | 意味 | 対処 |
|---|---|---|
| `Full` | 書き手: reject リングが満杯。書き手は `dropped` に数える。データは書き手の手元に残る | 読み手が消費してから送り直すか、捨てる |
| `Lost(n)` | 読み手: overwrite リングで n 件追い越された。`tail` はもう進んでいる | 欠けを記録して読み続ける |
| `Retry` | block の読み出しが書き込み区間と重なり、値を返していない | 読み直す |
| `Corrupt` | 読み手: スロットの `seq` か長さが書き手の作らない値（`overwrite` では `head` と合う後の周回でもない）、`head - tail` が深さを超えた（`reject`）。失敗したスロットは読まれないので、直るまで同じ誤りが続く。一括の呼び出しはその前の正しいスロットを消費済みのことがある | 端点の使用をやめる（相手が壊れているか、別の宣言でビルドされている） |
| `LinkLost` | RP1 側（rp1-link）: shm の窓が失われた（PERSTn）か、端点のセッションの検証に失敗した（boot epoch か世代が変わった）。latest: 全 1 を読んだ | 回復しない。RP1 を読み込み直す |
| `WrongMode` | リングの overflow モードに無い呼び出し（overwrite リングへの RPC 要求や `newest`） | 呼び手の誤り |
| `Layout` | `attach` に渡したマッピングが端点に合わない（整列、長さ、深さ、要素の大きさ） | 宣言の領域どおりに attach する |
| `OutOfBounds` | block の語の範囲が値を越える | 呼び手の誤り（`Block::<T>::WORDS` 以内） |
| `ReplyFailed` | RPC `Server`: 以前の `serve` が要求を取った後、応答を公開できなかった（要求と応答の添字が対応しない）か、公開した応答の通常の通知でセッションの喪失が分かった。原因はその呼び出しが返した。以後の `serve` が返す。待機では走査がこの `Server` に達したときに `WaitError::Link` に包んで返る（§2.5）。drain 後の直接 RPC の通知での喪失は記録されず、以後も `LinkLost` が返る | 回復しない。RP1 を読み込み直し、端点を開き直す |

`rp1_proto::shm::HeaderError`（`Header::open`）:

| エラー | 意味 | 対処 |
|---|---|---|
| `Misaligned` | ヘッダーのマッピングが 8 バイト境界に無い | 呼び手の誤り。ヘッダー領域を丸ごと map する |
| `NotPublished` | 世代が 0 か奇数（未公開か公開し直している最中） | RP1 が窓を Ready にしてからやり直す |
| `Incompatible` | 世代は公開済みだが magic、ヘッダー長、版が違う | ファームと読み手を同じツリーからビルドする |
| `OtherFirmware` | NOTE の SHA-256 が違う | ファームとその NOTE を同じビルドから起動する |
| `Capabilities` | 合意 caps が呼び手の値と違う、または呼び手の値に未知の bit がある | 要求・mailbox の結果・ヘッダーを比べて起動の交渉を調べる |
| `OtherSession` | 世代か boot epoch がセッションと違う | 新しいセッションを開く |

`rp1_proto::note::Error`（NOTE の解析。失敗した record の kind かバイト位置を持つ）:

| エラー | 意味 |
|---|---|
| `Envelope` | ELF note の枠（名前、長さ、padding）が不正 |
| `OtherType { found }` | ELF note の type が `ELF_TYPE` でない |
| `OtherVersion { found }` | descriptor の版が `VERSION` でない |
| `Header` | descriptor のヘッダー（magic、長さ、予約語、CRC）が不正 |
| `Framing { offset }` | そのバイト位置で record の枠が壊れている |
| `Record { kind }` | その kind の record の値か flags が不正 |
| `Duplicate { kind }` | その kind の record が多すぎる（1 回、`SHM_REGION` は 64 回まで） |
| `Missing { kind }` | 必要な record が無い（必須の record、`SHM_REGION` や LINK の host vector に対する `LINK_WAKE`、`LINK_WAKE` に対する `LINK`） |
| `UnknownCritical { kind }` | この読み手の知らない critical record |
| `WakeAbi { found }` | `LINK_WAKE` の wake ABI がこの読み手のものでない |
| `Conflict { kind, with }` | kind の record が with の record と矛盾する（mailbox と領域や area、経路と IRQ の割り当て、startup doorbell と所有権など）。IRQ で通知するリングや credit を使うリングのコアに LINK のドアベルか host vector が無ければ `Conflict { kind: SHM_REGION, with: LINK }` で、Linux はこの NOTE を開かない |
| `Overlap { first, second }` | `SHM_REGION` の first 番目と second 番目（NOTE 内の順、0 から）が DDR か SRAM で重なる |
| `SameName { first, second }` | `SHM_REGION` の first 番目と second 番目が同じ名前 |

`OtherType`、`OtherVersion`、`UnknownCritical`、`WakeAbi` は、ファームと読み手のツリーが違う。両方を同じツリーからビルドする。
それ以外は rp1-build が正しい宣言から作らない NOTE で、ファームをビルドし直す。

`rp1_proto::bundle::Error`（bundle と cmdline の token）:

| エラー | 意味 | 対処 |
|---|---|---|
| `NotBundle` | magic が無い | config.txt が `rp1-bundle.img` を initramfs として読むか確かめる |
| `Truncated` | magic はあるが 32 バイトのヘッダーの途中で終わる | `rp1-bundle.img` をコピーし直す |
| `Unsupported` | bundle の版が違う | bundle とローダーを同じツリーからビルドする |
| `Header` | 要素数、ヘッダー長、全体長、予約バイトのどれかが合わない | コピーし直す（切り詰めか破損） |
| `Entry { index }` | その要素が不正（kind、flags、整列、重なり、範囲） | ビルドし直すかコピーし直す |
| `Missing { kind }` | 必須の要素（ファームかカーネル）が無い | ビルドし直す |
| `NoToken` | 起動引数に `rp1.bundle=` が無い | 生成した cmdline.txt を使う |
| `RepeatedToken` | `rp1.bundle=` が 2 回以上ある | 生成した cmdline.txt を使う |

`rp1_linux::Error`:

| エラー | 意味 |
|---|---|
| `Io` | system call の失敗。UIO ノードや boot DT の NOTE が無い、UIO の属性がファームと合わない |
| `Shm(..)` | 上の `rp1_proto::shm::Error`（`Lost` を除く） |
| `Note(..)` | boot DT の NOTE が不正か別の版（`rp1_proto::note::Error`）。status と doorbell に要る LINK record が無いと `Missing { kind: LINK }` |
| `Header(..)` | 上の `rp1_proto::shm::HeaderError`（`OtherSession` を除く。それは `PeerDown(Restarted)`） |
| `RegionCount { header, note }` | ヘッダーの領域数と NOTE の `SHM_REGION` 数が違う（ヘッダーの digest は NOTE と一致した）。ヘッダーが公開した領域数を NOTE とファームの宣言と比べる |
| `Lost(n)` | overwrite リングで n 件が上書きされた。次の読み出しはその後から続く |
| `Timeout` | 期限までに進捗が見えなかった。`send_until` では値は送られていない。締切を過ぎた `call` は要求を送らない |
| `NotifyLost` | readiness 待ち（`wait`、`wait_any`、`WaitSet::wait`、IRQ の `wait_writable` / `send_until`。それぞれ `_until` 形も）で、arm 後の期限の走査でデータか空きが見えたが count が届いていない。データ・空きは残る。データを返す受信（`recv`・`recv_into`）と RPC は返さない。`wait_ready` でも起こる（§4.1） |
| `InvalidDeadline` | timeout を単調時計の期限として表せない |
| `Unsupported` | ファームか端点がその待機・capability を持たない。起動では pin なし、提供 caps の不一致、必須 caps の不足（Ready 参加時も含む） |
| `NoSharedMemory` | NOTE が共有メモリを宣言していない |
| `Startup(StartupError)` | RP1 がこの boot の共有メモリ起動を拒否した（§4.1） |
| `Busy` | listener か端点を別の所有者が持っている、RPC の枠がすべて未回収、block の書き込み区間が開いているか、開いたまま残っている（§5） |
| `NoSuchEndpoint` | その名前で開ける端点が無い: その名前の ring・block が NOTE に無い、名前が `-` を含む（`<name>-dn` / `<name>-up` は channel・RPC の片側で、その端点からだけ開く）、channel・RPC を他方として宣言された名前で開いた（RPC を channel として、channel や未宣言の名前を RPC として）、channel の 2 本のリングがどちらも無い。存在する ring・block の種類・向き・型が違うときは `WrongEndpoint`。ファームが宣言する端点を開く |
| `PeerDown(PeerDown)` | RP1 がもう使えない（セッションの有無を問わない）: `Terminal { core, state, reason }`（コアが停止・panic・fault を公開）、`Restarted`（操作がセッションか ticket をもう確かめられず、診断の読み出しでは `LinkDown` と分からなかった。原因の 1 つは RP1 の再起動で、boot epoch か世代が変わる。publisher（送信と credit）の確認か seq の readback の失敗は、続く `SHM_STATUS` の読み出しで分ける（§4.2））、`LinkDown`（その操作の診断の読み出しで到達できないと分かった: BAR2 の読み出しが `0xffff_ffff`（PCIe link down。`Firmware::open`・`Monitor::status`・起動・セッション）、RP1 が窓の喪失 `SHM_WINDOW_LOST` を公開した（起動・セッション）、起動中に公開された `PLAT_PCIE` が `PcieState::Lost`。`Monitor::status` がこれを返すのは ABI 語か EPOCH が全 1 のときだけで、公開された `SHM_WINDOW_LOST` は `Ok(Status { shm: ShmState::WindowLost, .. })` として返す。再試行では戻らない。RP1 を再ロードする）、`Supervisor`（独立した supervisor が失効させた） |
| `Abi { firmware }` | ファームの状態語の版が違う（§9） |
| `NoSession` | `wait_ready` がまだセッションを開いていない |
| `TakeoverUnproven` | 安全な引き継ぎを確認できない: epoch が起動後の最初の値でない（F-4）か、所有者語が readback で一致しない（§4.1）。CM5 の再起動が必要 |
| `NoStatus` | 状態語がまだ有効でない。`Monitor` は起動中・読み出し中の再起動でも返す。`wait_ready` でも ABI 語に `"RL"` が無いときに返す。起動を確認してから再試行する |
| `WrongEndpoint` | その名前の ring・block はあるが、種類・向き・型が違う（block を ring として開いた、Linux 向きのリングを RP1 向きとして開いた、要素の型が違う、channel・RPC のリングの型が違うなど）。宣言どおりに開く。channel を RPC の client として、RPC を channel として開くと `NoSuchEndpoint` |
| `InvalidPair { name, reason }` | NOTE の `<name>-dn` / `<name>-up` が対を成さない。`reason`（`PairFault`）: `MissingRing`、`Direction`、`Cores`、`RpcDepth`、`RpcOverwrite`。宣言を直す |
| `ReadOnly` | `writer = "rp1"` の block への `write` / `begin_write` / `reclaim`。Linux は読むだけ |
| `SharedBlock` | `writer = "both"` の block への `write`。`begin_write` を使う |
| `Protocol(Protocol)` | 起動応答が手順外（§4.1）。`Status { status }` は未知の結果、`InvalidAcceptance { accepted, offered }` は提供外の合意 |

## 8. 決定

1. link ページ: 共有 SRAM の最後の 16 KiB を使い、ファームのイメージは 48 KiB に収める。将来リングを Linux の DDR だけに置く実装（`placement = "linux"`）を選べるよう、宣言と note に項目を予約する（§1.2）。
2. 満杯時: 既定は `reject`（`Full`）。上書きする `overwrite` も選べる（§2.3）。
3. 通知の間引き: 通知側は待機側が新しい ticket を arm したときだけ通知する（§3.3）。
4. Linux プロセスの再起動: `tail` を共有メモリに残して続きから読む。

## 9. ファームの状態語（link ページ 0x40〜0xbf）

すべて `u32` LE。ローダーによるゼロ化後の書き手は 1 つ: `EPOCH` / `ABI` は proc0、コアのブロックはそのコア。RMW は無い。

| オフセット | 語 | 内容 |
|---|---|---|
| 0x40 | `EPOCH` | proc0 が起動時に 奇数 → 両ブロックのゼロ化 → `ABI` → 偶数 の順に書く。`ABI` が一致していれば前の値（奇数なら 1 つ下の偶数）+ 2、でなければ 2。和が 0（`0xffff_fffe` からの桁あふれ）なら 2 にし、有効な `EPOCH` は 0 にならない（起動時ゼロの語がどの起動にも一致しない） |
| 0x44 | `ABI` | `"RL"` + 版 `u16 = 0x0204`（語全体は `0x0204_4c52`） |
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
  - `status()`: `ABI` が一致し `EPOCH` が 0 でない偶数で前後同じときだけ返す。最初の `EPOCH` が 0 か奇数なら ABI の版を調べず `NoStatus`（全 1 は `LinkDown`）。
    `"RL"` で版が違う `ABI`（版 2 のファームなど）は、両方の版を書いたエラー。`PLAT_PCIE` / `PLAT_SCMI` は rp1-proto の
    `PcieState::from_word` / `ScmiState::from_word`（rp1-hal と共用）で解釈し、`linux-status` は `pcie=Up scmi=Serving(requests=N)` の形で出す。
    `STATE` が終端のときに限り、barrier の後に読んだ詳細は確定した値。実行中の詳細は返さない。2 つのコア・`BEAT`・`SHM_*` が同じ時点の値である保証は無い。
    BAR2 が `0xffff_ffff` を返したらリンク断のエラー。
  - `health(window)`: 終端・未知の状態のコアは `Down`。宣言 `heartbeat` のあるコアの `BEAT` を
    `max(window, 2 × 宣言した周期の最大)` あけて 2 回読み、変わらなければ `Stalled`。宣言どおりに打つコアを `Stalled` と言わない。
  - `Monitor::open()` は `rp1:link` を読み取り専用で開き、byte 0 を共有ロックする（STATIC）。読み取り専用 mmap は確認済み（HW、2026-11-18: 標準カーネルの実 OS と BusyBox 環境）。

## 10. lease と arm（配線済み、wire 未凍結）

安全出力を Linux が生かし続けるための 1 語。規則は `rp1_proto::safety::lease`（feature `unstable-safety`）にあり、ホスト模型で調べる。
RP1 側は `[package.metadata.rp1.safety]` の `lease_ms`（[safety.md §1.1](safety.md#11-lease_ms)）、Linux 側は `rp1_linux::lease` が同じコードを動かす（**STATIC**）。
実機の行（`lab/lease`）はまだ走らせていない。この節の時間は **HYP**。

link ページの語（**STATIC**。`lease_ms` の無いファームでは全部 0 のまま）:

| offset | 語 | 書き手 |
|---|---|---|
| 0x100 | `LEASE` | Linux（lease の保持者。OFD lock の byte 2） |
| 0x110 | `SAFE_STATE` | 監視 |
| 0x114 | `TRIP_ARM` | 監視 |
| 0x118 | `TRIP_REASON`（bit 0..7。上位は無視する） | 監視 |
| 0x11c / 0x120 | `TRIP_AT_LOW` / `TRIP_AT_HIGH`（RP1 の TIMER、µs） | 監視 |

監視の判断は RP1 の中だけの共有 SRAM の写しで行い、毎 tick の最後に `TRIP_ARM` → DSB → 理由・時刻 → DSB → `SAFE_STATE` の順にページへ写す。
Linux がこの 5 語を壊しても判断には使われず、次の tick で直る。`TRIP_*` は次の trip まで前の arm の記録を保つ。
理由: 1 Expired、2 Disarm、3 Latch、4 Conditions、5 PrepareTimeout、6 PinAudit、7 Clock。8 は予約。知らない理由は番号のまま返す。

`LINK` の版と layout（0x0204）は変わらない。lease を使うファームの NOTE は SAFETY レコードの lease の形
（[declaration-and-note.md §2](declaration-and-note.md)）を持ち、それを知らない読み手は note 全体を拒否する。

```
LEASE       Linux が書く   arm << 4 | feed     arm 28 bit は監視が提示した世代。feed 1..15 を順に、0 = その arm の取消し
SAFE_STATE  監視が書く     arm << 4 | state    0 Off, 1 Idle（arm は提示）, 2 Preparing, 3 Armed, 4 Exhausted, 5 Blocked
TRIP_ARM, TRIP_REASON, TRIP_AT_LOW, TRIP_AT_HIGH   監視が書く。TRIP_ARM を最初、SAFE_STATE を最後に書く
```

- 監視（`Watcher::tick`、周期 S）: 提示は Blocked で条件が揃い、latch が 1 周期変わらず、前の提示から 1 s 以上の tick に 1 回だけ。Idle は提示と同じ arm の feed で Preparing（`PREP = A`）。
  lease があれば、Preparing は latch・条件、`LEASE` の新しい feed、期限（最後に受け取った feed の tick から L）、arm 違い・取消しの順に、
  Armed は新しい feed、期限、latch・条件、arm 違い・取消しの順に見て、feed 以外のどれかで抜ける。
  Armed に入っても `last_feed` は数え直さない。Preparing からも Armed からも、抜ける時は `PREP = 0`、理由と時刻を記録して Blocked。
  失効は RP1 だけが決める。Blocked から自動で Armed に戻る道は無く、次の arm には Linux の新しい要求が要る。
- Linux（`Lease`）: lease lock を取ったら必ず `take`（`LEASE` を読み戻し、`SAFE_STATE` の arm A を読み、`A << 4 | 0` を書く）。以後 A より新しい提示だけを使う。
  `SAFE_STATE` が全 1（線断）なら何も書かずに失敗する。`arm` は提示を待って要求し、Armed まで feed する。Armed のまま次の `arm` を始めると、持っている arm を先に取り消す。
  通常の feed は、直前に store した呼び出しが読んだ時刻との差が g = floor(S/8) 未満なら store しない。新しい arm の要求は常に store する。feed の番号は arm をまたいで 1..15 を回る。
  arm を待つ間、自分の使えない arm（`take` で読んだ A 以下）がまだ Idle・Preparing・Armed に見えれば、`A << 4 | 0` を書き直す（取消しも g の間引きに従い、`take` の取消しも 1 回の store に数える）。
  死んだ前任の古い語が取消しの上に着いても、これで提示が引っ込む。
- 窓を失うと（`SHM_STATUS` が `SHM_WINDOW_LOST`）、監視は次の tick で arm を終わらせ（`Conditions`）、それより前に着いた要求も release せず、以後は提示しない。
- 要求が着いた直後に client が死ぬと、その arm は一度 release されうる。それでも最後の store から下の表の上限で safe になる。監視からは生きた client と区別できない。
- **1 回の `arm` は 1 つの arm だけを要求する。** 要求した arm が Armed と見える前に終われば（release と trip の両方を見逃した場合を含む）`Refused` で返り、次の提示を要求しない。
  出力は一瞬 release されたかもしれない。もう一度 arm するかは呼び出し側が決める（模型の A11、変異 `RearmInOneCall`）。
- 知らない `SAFE_STATE` は `Protocol::SafeState` のエラーで、「trip なし」にはしない。`arm` の途中なら要求を取り消してから返す。
- `rp1_linux::Lease` は store の前に毎回 session を調べ、`take`・`arm`・`feed` ではさらに両コアの状態を調べる。だめなら何も書かずにエラーを返す。
- `read_trip`: `SAFE_STATE` → 理由・時刻 → `TRIP_ARM` の順に読み、Blocked・Exhausted なら `TRIP_ARM == arm`、他なら `TRIP_ARM < arm` の時だけ採る。
  `SAFE_STATE` は 1 回で足りる。記録は arm ごとに 1 回で `TRIP_ARM` は増えるだけ、最初に書いて最後に読むので、新しい記録の語を 1 つでも読めば `TRIP_ARM` も新しく、比較で落ちる。
- `Timing::feed_fits(F, M)` の条件は `g > 0`、`F + g + S + M <= L`、`S + M < 13g`（g = floor(S/8)）。F は、1 回の `feed()` の開始から次の `feed()` の終わりまでの上限（呼び出すスレッドの preempt を含む。間引かれた呼び出しは store しないので、store の間隔は最大で F + g）。S + M は連続する `LEASE` 読出し間隔の上限。
  NOTE の読み手は lease の範囲（`4S <= L` ほか）を調べ、その範囲のどの値でも F は正（STATIC、全数試験）。`Lease::feed_budget()` が F を返す。
- **時間**（S = 監視周期、L = `lease_ms`、W = FORCE 1 回、M = 1,000 µs = SysTick の期限から、`LEASE` の読みと FORCE の最初の store の遅い方まで。**HYP**）:

  | 規則 | 式 | S = 5 ms、L = 100 ms |
  |---|---|---|
  | 最後の store が着いてから出力が safe になるまで | ≤ L + 2S + 2M + W | 112 ms + W |
  | FORCE の開始。監視が最後の feed を見た時刻から | L より後、L + S + M 以内 | 100〜106 ms |
  | 失効しない feed の間隔（1 回の `feed()` の開始から次の終わりまで） | F ≤ L − S − M − g | 93.375 ms |
  | 着いた `disarm()` から | ≤ S + M + W | 6 ms + W |

  監視は `LEASE` を先に読む。語が変わっていれば、その tick の最初に読んだ時刻を最後の feed の時刻にしてから期限を調べる。時計を読んでから `LEASE` を読むまでは最大 M ずれるので、
  期限を先に調べると、F を守った client の arm が失効しうる（0 < L mod S < M の組）。F は、NOTE が宣言できる全 3,234,070 組で成り立つ（STATIC、全数試験。1 周期分の余裕を含む）。
  Linux の時計は store の間隔を決めるだけで、ずれても失効が早まるだけ。生きた client でも F より長く止まれば arm を失う（`Expired`）。Linux の遅れに上限は無い。

**STATIC（ホスト模型、`safety::tests`）**: 自作の幅優先列挙器で、監視の tick・前任 P・後任 Q・trip の読み手・環境の全 interleaving を、実コードを 1 アクセスずつ止めて調べる
（5×10^6 状態・120 s・1 GiB のどれかを超えたら不合格）。行ごとに 1 つ以上の規則を外した変異で反例が出ることも試験にしている。調べた領域は次のとおりで、これより広い主張はしない。

共通の縮約（全部の行）: L = 4S、prepare = 4S、1 s → 2S（提示の間隔は L・prepare と比べないので論理は同じ。提示間隔 ≫ L の比は見ていない）。
模型の tick の実行中は時間が進まず、監視と Linux は同じ整数時計を使う。監視だけが読む語（latch・条件・PREPARED）は tick の開始で変わる（m4 の直前だけ別に trip が入る）。Q は P の死後に 1 度だけ始まり、死なない（3 人目の引継ぎは見ていない）。
下の「呼び出しは時間 0」は、Linux の 1 回の呼び出しの中で時間が進まないこと（止まるのは呼び出しの間、死は任意の step）。その行では、生きた client の store は発行と同じ時刻に着く。

| 行 | 領域 | 結果 |
|---|---|---|
| A1（Preparing・Armed）、A2、A8（引継ぎ） | 時刻単位 S/2、間引き S/2、M = S、呼び出しは時間 0、P と Q は任意の呼び出しで諦める・取り消す、P は死ぬ | 成立 |
| 同上、呼び出しの中で時間が進む | 同上（Q は諦めない）、生きた client の store が遅れて着く。trip 報告だけの半分と条件の破れだけの半分に分けた（下） | 成立（4.69M と 2.44M） |
| 同上、drain なし（読みは自分の store だけを着かせる） | 同上で trip 報告・条件の破れなし、M = S/2 | A1・A8 成立 |
| A2、A3、A3b（直前 1 周期に trip 報告が無いこと） | 引継ぎの 1 行目と同じ | 成立 |
| A4、A7 | S/2、P だけ、P は死ぬ（死んだ P の store が遅れて着く） | 成立 |
| 同上、呼び出しの中で時間が進む | S/2、P だけ、P は死なず諦めない、生きた P の store が遅れて着く | 成立 |
| A10（Q が要求した arm で監視が 1 s + prepare + 4S 以内に Armed） | 引継ぎの 1 行目から Q は諦めない。任意の状態から trip なし・条件成立・owner は prepare − S − M 以内・Q が毎単位動く。上と同じく 2 つに分けた | 成立（3.98M と 2.33M） |
| A10、drain なし、calm の宣言から数える | trip 報告なし、P は諦めない、M = 0 | **反例**（前任の古い語は calm の後いつ着いてもよいので、上限は数えられない） |
| A10、drain なし、前任の最後の store が着いてから数える | trip 報告・条件の破れなし、M = S/2、P は諦めない・取り消さない（死は任意の step） | 成立（後任の再取消しで。再取消しを外すと反例） |
| A9 | S/2、Linux client なし（Blocked と Idle からの記録。`read_trip` は Blocked・Exhausted とそれ以外しか区別しない） | 成立 |
| A5、A6、A7（feed の余裕） | 時刻単位 S/16、間引き S/8、P だけ、F 以内に必ず呼ぶ、owner は直ちに準備、tick の遅れは 0・M − 1・M、L ∈ {4S, 4S + M − 1}、M ∈ {0, S/8, S/2}、呼び出しは時間 0 | 成立。F = L − 1 でも早い trip は無く、F = L で出る（M > 0） |
| A5、A7（feed の一周） | 同上で L = 4S、F = S/2、M ∈ {9/16 S, 10/16 S, S}、呼び出しの中で時間が進む | M = 9/16 S で成立、10/16 S 以上で早い trip（遅い trip は無い） |
| A5（整数の間引き） | S = 15、L = 60、M = 0、F = 1、および S = 23、L = 92、M = 2、F = 2 | 前者は一周して早い trip（式で拒否）、後者は成立 |

A10 の終点は、生存中の Q が要求した arm に対して監視の状態が Armed に入った時点。Q の `poll_arm()` が `Ready(Ok(A))` を返すまでの時間は模型の範囲外。

- **行の分け方**（1 つの行では上限の 80 % を超えた: 引継ぎ・呼び出し中の時間 4.67M、A10 4.28M。どちらも `poll_arm` が feed の後にもう 1 回読むようになる前の値）: 環境が trip を報告する半分（条件は常に成立）と、条件を破る半分（報告なし）。
  両方ある実行は、条件を破った tick を「その tick にコア 0 の報告」に替えた前の半分の実行になる: どちらも Idle・Preparing・Armed では `broken` で block し（理由はこの行では読まない）、
  Blocked ではちょうどその tick だけ提示を控える（報告は latch を 1 周期不安定にし、次の tick では安定に見える。条件も次の tick では成立）。違うのは `seen`・`acked`・latch の数だけで、
  これを読むのは監視自身の比較だけ。m4 の直前の報告は前の半分にある。
- A10・drain なし・前任の最後の store から数える行で「P は諦めない・取り消さない」とした縮約は結論を弱めない: P の古い語は floor 以下の arm しか名指せず、監視は新しい arm の Idle ではそれを無視し、
  Preparing・Armed では feed でも取消しでも同じ `Disarm`、古い arm の Idle では取消しの方が後任を助けるだけ。
- 式には S + M + S/8 の余裕がある。監視は期限を過ぎた tick でも新しい feed を先に数えるので、時計と `LEASE` を同時に読むこの模型では、M > 0 の全点で F = L − 1 でも切れず、F = L で切れる。
  時計を読んでから `LEASE` を読むまでの遅れ（M 以下）は、上の全 3,234,070 組の試験が見る。
- feed の番号は 15 で一周する。時計を読んでから store を出すまでに次の呼び出しの直前まで遅れうるため、15 回の store の最短幅は 13g。
  連続する `LEASE` 読出しの間隔が 13g に達すると、番号が一周して「feed なし」に見え、早く trip しうる。S が 8 の倍数の場合だけ `S + M < 13g` は `8 × M < 5 × S` と等価になる。
- 前提（HYP、実機未確認）として、実時間の `LEASE` 読出し間隔を S + M 以下に収めるには、IRQ 入場の遅延に加えて、入場から読出しまでの可変遅延を含める。
  監視と Linux の時計の速度差も含め、expiry 側では F と g の上限、周回側では g の下限と読出し間隔の上限を共通の時間単位で保証する。
- 前提: 別のプロセスの posted 書き込みは、出した順に RP1 に着く（実機では未確認の H）。安全性（A1・A8）はこれに依らない。A10 の上限を前任の死から数えることだけが依る。
  前提が無いと、死んだ前任の古い語が後任の取消しの後に着いて取消しを上書きし、監視は Idle(A) のまま提示を引っ込めない。後任は A 以下の arm が見える間取消しを書き直すので、
  古い語が着き終われば 1 s + prepare + 4S 以内に監視が Q の arm で Armed になる（模型）。古い語がいつまでに着くかの上限は前提の側に残る。再取消しを外した変異では上限なしに待ち続けた（模型の反例）。

## 11. 安全出力の gate（配線済み、wire 未凍結）

`rp1_proto::safety::gate`（feature `unstable-safety`）: 安全出力を FORCE する手順、監視が RELEASE する手順、owner の準備と駆動、各コアの backstop。
共有 SRAM の語と IO_BANK0 / PADS_BANK0 のレジスタへのアクセスは全部 trait `Io` を通る（1 呼び出し 1 アクセス）。
rp1-hal の `safety`（`[package.metadata.rp1.safety]`、[safety.md](safety.md)）が同じ関数をハードウェアの `Io` で動かす。語は RP1 の中だけの共有 SRAM にあり、
wire に載るのは lease の語（§10）だけ。core の終わりは `gate::end`（`fault` はその Fault 版）。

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
  状態語を Running と読み、Armed・EN = RUN が監視の次の tick まで残る（模型の反例、B9）。この順で [safety.md §5](safety.md#5-保証表) の「owner の panic・fault・stop」の行の上限は、release と競合しても
  **例外入場 + 状態語の store と DSB + W**（release の RUN が後に着いた場合も m4 が状態語を見て FORCE するので、その間の EN は B2 の窓 W_r の中）。前の順では競合時 S + M + W だった。
- owner（`Owner`、呼び出しは全部 1 つの文脈）: `service` は `PREP` に新しい arm が出たら IDLE を発行してから単調時計を読み、そこから `settle()` が過ぎた後の呼び出しで `PREPARED = A`。`PREP` が 0 か別の arm になれば準備を捨てる。
  `drive` は d1 `PERMIT` を読み（0 なら `NotArmed`）、d2 snapshot の session と arm を照合（違えば `Stale`）、d3 指令を計算、d4 `PERMIT` を読み直し、d5 書く。
- backstop（`Backstop`、各コアの SysTick）: 自分の報告が `ACKED` に入っていない間、毎回 FORCE。`MON_BEAT` が 4S 動かなければ、その停止につき 1 回 trip を報告し、動くまで毎回 FORCE。
  監視コアでは監視の tick が backstop を兼ねる（Armed 以外では毎 tick FORCE、Armed では latch の変化で trip）。

**STATIC（ホスト模型、`safety::tests::gate_model`）**: §10 と同じ列挙器（5×10^6 状態・120 s・1 GiB のどれかを超えたら不合格）で、2 コアの全 interleaving を実コードを 1 アクセスずつ止めて調べる。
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

縮約（全部の行）: 監視は lease なし（arm の要求は環境の `LOCAL_ARM`。lease の経路は §10）。G1〜G3 では提示の間隔 0・準備の期限なし（条件の破れで同じ遷移に届く）、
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
G4 は他の模型の拘束（深さ 2 の FIFO、時刻単位 S/8）を緩めており、B6・B8 はこの縮約の下でだけ成り立つ。

- **「Armed なのに端子は SAFE」（記録した trace、`f3_a_late_force_leaves_armed_with_the_pins_forced`）**: 監視コアの thread の報告が t2 と t3 の間で tick に横取りされ続けると、監視は報告を見て Blocked、
  次の提示がその報告を承認し、owner が準備し、release で Armed になり、その後に t3 の FORCE が着く。全報告が承認済みなので監視も backstop も動かず、Armed・`PERMIT = A`・EN = SAFE が残る。
  安全側（出力は止まる）だが、gate のどの規則もここから出ない。出すのはピン照合（[safety.md §3](safety.md#3-動き)の「健康」）だけなので、**rp1-hal の safety はピン照合を必ず含む**。
- m4 の FORCE を外しても時刻なしの行は破れない（G1 で成立を確かめた。続く trip が同じ tick で FORCE する）。m4 の FORCE は PRIMASK の中で窓を W_r に閉じる時間の規則で、safety.md §5 の時間の行が受け持つ。
- m4 が無い時に破れるのは B2 ではなく B5（`PERMIT = A` のまま EN が RUN なので、B2 の語には出ない）。
- 前提（**H**、実機未確認）: APB の readback で自分の store が完了する、2 コアの APB store は readback の順に見える（m4 の論証全体がこれに載る。`lab/s1a-premises` が実機で調べる）、`settle()` は IDLE の発行からバス反映と PWM の更新が完了するまでの上限。
  時間の上限（M、M'、W、W_r）は safety.md §5 の UNKNOWN のまま。PIO dead-man、ピン照合、PERSTn、lease との組み合わせは模型の外。
- 行の大きさの規則: どれかの上限の 80 % を超えた行は、次に変更する前に分ける（分けても全実行が残ることを論証する）。
