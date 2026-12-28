# RetroCastX ゲートウェア(Colorlight i5 / LiteX)

**ステータス: step2(テストパターン・ストリーマ)実装済み・シミュレーション検証済み**(実機は入手待ち)。
ローカル環境: `~/opt/oss-cad-suite` + `gateware/.venv`(LiteX一式、gitignore済み)。

```sh
export PATH="$HOME/opt/oss-cad-suite/bin:$PATH"
.venv/bin/python retrocastx_stream.py --build   # -> build/colorlight_i5/gateware/colorlight_i5.bit
.venv/bin/python sim_stream.py                  # 実機不要のプロトコル検証(Migenシミュレーション)
.venv/bin/python sim_arp.py                     # 受信からのARP学習(retrocastx_net.py)の検証
.venv/bin/python sim_dualport.py                # LAN0 / LAN1 の2ポート MAC(受けたポートへ返す)の検証
.venv/bin/python sim_status.py                  # 共有I2C(TVP7002 + EEPROM)の検証
.venv/bin/python sim_eeprom_cfg.py              # 個体設定ページ(EEPROM)の読み書き検証
.venv/bin/python sim_drgb_capture.py            # デジタルRGB の取り込み(ドット位置・RGBI4 の送出)
.venv/bin/python sim_capture_bundle.py          # 複数の LINE を1つの UDP にまとめる(retrocastx_bundle.py)
.venv/bin/python sim_latency.py                 # 表示遅延の計測(白黒の差し替えと時間の数え方)
PYTHON=.venv/bin/python bash tools/run_sims.sh  # CI と同じ一式を並列に回す(JOBS で本数)
```

## 表示遅延の計測(フォトトランジスタ)

ボードが映像を送り出してから PC のモニタに実際に出るまでを、画面に貼った
フォトトランジスタで測る(`retrocastx_latency.py`)。Viewer の中の
時刻では測れない、コンポジタと液晶自身の遅延まで入った値になる。

| J7(デバッグ端子) | | フォトトランジスタ |
|---|---|---|
| pin9 dbg7(R3) | → | コレクタ |
| pin1/2 GND | → | エミッタ |

オシロで波形を見るときは **pin10 dbg8(N4)のマーカー**を使う。計測中(白いフレームを
送り始めてから、光ったと判定するまで)だけ High になるので、立ち上がりでトリガすれば
「光り始めるまで」と「センサーがしきい値を切るまで」を分けて読める(幅 = 計測値 + 10µs)。

FPGA の内蔵プルアップで受けるので抵抗は要らない(光ると Low)。光ると High を
出すセンサー基板なら Viewer で極性を反転する。Viewer の詳細表示に出る
「表示遅延」で開始すると、ボードが映像を黒/白のフレームに差し替えて計測を
繰り返し、回数・最小・平均・最大を返す。起点は**白いフレームの最初のライン
(VSYNC直後)を送り始めた時刻**なので、センサーを画面の下に貼るほど液晶の
走査ぶん遅く出る。CONFIG は [docs/protocol-v0.md](../docs/protocol-v0.md) の
「表示遅延の計測」。★入力信号が要る(キャプチャしたラインを差し替えるため)。

## デジタルRGB(TTL RGBI + HS/VS)

`gateware/retrocastx_drgb_capture.py`。CONFIG 0x3A video_src = 1 で TVP の取り込みと
切り替え、HSYNC からドットを作り直して RGBI4(pixfmt 6)で送る。作りと実機で
試す手順は `docs/TODO.md` §0b。2枚目の基板を信号源にして映ることを確認済み
(2026-12-17)。**本物の PC はまだ繋いでいない**。

    python3 -m retrocastx.cfg get 0x0070   # fH
    python3 -m retrocastx.cfg get 0x0075   # 極性(測定値。決め打ちしていない)
    python3 -m retrocastx.cfg get 0x003B   # 256ライン分のライン長(0 なら絵が出ない)

### 2枚目の基板を信号源にする

`retrocastx_drgb_gen.py` は、デバッグ端子 J7 から擬似デジタルRGB を出すだけの
専用ゲートウェア(キャプチャの機能は無い)。ジャンパ線10本で10芯フラットケーブルに
つなぎ、v1.0 基板の入力4(J6)へ送る。絵は上半分が16色の縦バー、下半分が
1ドット幅の白黒縞。

```sh
.venv/bin/python retrocastx_drgb_gen.py --build                     # IBM CGA(正極性の同期)
.venv/bin/python retrocastx_drgb_gen.py --build --mode pc6001mk2sr  # PC-6001mkIISR(負極性)
.venv/bin/python retrocastx_drgb_gen.py --build --mode pc6001mk2sr_320  # 同、320ドット表示(htotal 455)
.venv/bin/python retrocastx_drgb_gen.py --build --mode invaders --sync xor  # 複合同期(or も可)
```

| ケーブル | 1(赤線) | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
|---|---|---|---|---|---|---|---|---|---|---|
| 信号 | GND | R | G | GND | B | I | GND | HS | VS | GND |
| J7 | 11 | 13 | 14 | 12 | 15 | 16 | 21 | 17 | 18 | 22 |
| FPGA | - | M4 | L4 | - | L5 | P16 | - | J16 | J18 | - |

- v0.9.0 と v1.0.x の J7 は同じ並び。30番は 3.3V なのでつながない
- ★**J6 からは出せない**。J6 の SN74LVC2G17 は入力専用で、FPGA 側を出力にすると
  バッファの出力とぶつかる
- 出力は 3.3V CMOS。5V TTL の機種とのレベルの相性は、これでは確かめられない
- GND の4本はすべて繋ぐ。1本でも甘いと HS/VS にひげが乗る
- 動いている間は LAN0 の緑LED が約1秒周期で点滅する

## S/PDIF の信号源(2枚目の基板 + PLT133/T10W)

`retrocastx_spdif_gen.py` は、2枚目の基板から S/PDIF を出す専用ゲートウェア。
手元の音源が 44.1k / 48kHz しか無くても、受け側の復号を 32k〜192kHz・16/20/24bit
で試せる。デバッグ端子 J7 から光送信モジュール PLT133/T10W(秋月 109598)を駆動し、
光ケーブルで v1.0 基板の光入力(J8)へ送る。

```sh
.venv/bin/python retrocastx_spdif_gen.py --build                      # 全21モードを5秒ずつ巡回
.venv/bin/python retrocastx_spdif_gen.py --build --rate 192000        # 192kHz の 16/20/24bit を巡回
.venv/bin/python retrocastx_spdif_gen.py --build --rate 96000 --bits 24 --dwell 10
.venv/bin/python sim_spdif_gen.py                                     # 送信の検査と、受信へつないだ検査
```

| PLT133/T10W | J7(下の列 = 基板の縁側) | |
|---|---|---|
| 1 Vin | 23(dbg17 = H17) | S/PDIF の信号 |
| 2 Vcc | 25(dbg19 = H16) | 常に High(16mA 駆動)にして電源にする |
| 3 GND | 27 | |

PLT133 の足の並びと同じなので、モジュールを J7 の 23・25・27 に直接挿せる。
0.1µF をモジュールの Vcc と GND の足(2番と3番)の間に直接付ける。

- 音は左 1kHz / 右 1.5kHz の正弦波、-12dBFS。チャネルステータスにレートと語長を載せる
- 受け側では `python3 -m retrocastx.cfg get 0x0002`(spdif_rate_hz)で今のレートが分かる。
  クロックは 25MHz から1段の PLL で作るので、**48k 系は +298ppm、44.1k 系は -118ppm** ずれて
  測れる(48000 → 48014、44100 → 44095)
- 語長は受け側の復号が上位16bit しか取らないので見えない
- ★**192kHz は非対応**(受けられる場合もある)。PLT133 と PLR135 はどちらも 16Mbps 品で、
  192kHz は 24.6Mbaud が要る。v1.0 基板で測ると、光を通ったあとのパルス幅の歪みで
  サブフレームを 16〜23% 落とす(語長が長いほど多い)。176.4kHz までは落とさない。
  192kHz に正式に対応した送信モジュールが無いので、これ以上は追い込まない(下の「パルス幅の分布」)
- デジタルRGB の信号源とは別のゲートウェアなので、同時には使えない。配線(J7 11〜18 / 21・22)は
  23 / 25 / 27 とぶつからないので付けたままでよい

## S/PDIF のパルス幅の分布(`--spdif-hist`)

光入力に着いたパルスを、レベル(High/Low)と幅(135MHz のサイクル数)ごとに数える診断。
`retrocastx_stream.py --build --spdif-hist` で作ったときだけ入る(LUT を 3% ほど使う)。

```sh
.venv/bin/python retrocastx_stream.py --build --spdif-hist
python3 -m retrocastx.spdif_hist                 # 1窓(262143 パルス)を数えて表示
python3 -m retrocastx.spdif_hist --windows 10 --json out.json
```

判定の境目(1.5UI / 2.5UI)を重ねて描くので、1UI・2UI・3UI の山が境目からどれだけ
離れているかが見える。合わせて、落としたサブフレームの数と、その理由
(セルの後半が 1UI でなかった / プリアンブルの読み違い)を出す。

2026-12 の測定(v0.9.0 + PLT133 → v1.0 の PLR135):

| レート | 理想の幅からのずれ | 落としたサブフレーム |
|---|---|---|
| 32k〜96kHz | ±1 サイクル(数え方の刻み) | 0% |
| 176.4kHz | 2UI が最大 15ns 縮み、1UI が 8ns 伸びる | 0% |
| 192kHz | 1UI が最大 19ns 伸びて 1.47UI(境目の直前)に届く | 16 / 18 / 23%(16 / 20 / 24bit) |

短いパルスが伸び、長いパルスが縮むのは帯域の足りない経路の形で、物差しと境目は
山の真ん中にある。原因は送信(PLT133)か受信(PLR135)のどちらかで、どちらかは分けていない。

## 起動時の個体設定とネットワーク

`retrocastx_i2c.py` は起動時に基板の EUI-48 EEPROM(24AA025E48)から
**MACと個体設定(ボード名 / 静的IP)** を読む。`sim_eeprom_cfg.py` は EEPROM を
**書込みまで含めて**模擬する ─ 8バイトページの折り返し、書込み中の無応答
(ACKポーリングが要る)、EUI-48 の書込み保護。手を抜いた実装がここで落ちる。

個体設定の変更は CONFIG 0x0046〜0x004D で、ホスト側は:

```sh
python3 -m retrocastx.identity                        # いまの設定を見る
python3 -m retrocastx.identity --name x68k-desk --save
python3 -m retrocastx.identity --ip auto --save       # リンクローカルに戻す
```

`retrocastx_net.py` は UDP/IPコアに「受信パケットから相手のMACを学習する層」を足した
もの(`LiteEthUDPIPCore` の代わり)。ARP要求に応答しない相手 ─ 別サブネットの
Windows ─ へも返せるようにするため。理由と挟む位置はファイル冒頭と
[docs/design-notes.md](../docs/design-notes.md) を参照。

step2 の内容(全てハードウェア実装、CPU不介在):

- **SUBSCRIBE受信**: 映像の送り先をSUBSCRIBE送信元(IP/ポート)に動的切替。
  最後のSUBSCRIBEから10秒で購読失効(PC側が2秒ごとに再送)
- **ANNOUNCE**: 毎秒送出 + SUBSCRIBE受信時に送信元へ即時ユニキャスト返信(発見用)
- **MODE**: 購読開始時に即時送出 + 毎秒再送
- **LINE**: テストパターン(`host/python` の `pattern.make_frame` と同一)を
  RGB555・512×512・30fps で 1ライン=1パケット送出(~126 Mbps)

`sim_stream.py` は UDPポート直結のシミュレーションで、生成パケットを
PC側実装(`protocol.py`/`receiver.FrameAssembler`)にそのまま食わせ、
再構成フレームが `pattern.make_frame` と(RGB555量子化を除き)**ビット一致**する
こと、MODEがLINEに先行すること、購読タイムアウトで停止することを確認する。

実機到着後の疎通手順:

```sh
# PC側(同一L2セグメント、192.168.10.x を推奨。発見だけなら食い違っていても可)
python3 -m retrocastx.discover                        # ANNOUNCEが見えること
python3 -m retrocastx.receiver --subscribe --dump out # SUBSCRIBE送出+パターン受信
```

タイミング収束済み(step2+音声, seed=3): **eth_rx 135.4MHz(制約125)/
sys 49.9MHz(制約45)/ aud 182.8MHz(制約12.29)**。
ポイントは `LiteEthUDPIPCore(..., with_sys_datapath=True)`(CRC等の広幅処理をsysドメインへ
移し、125MHzのethドメインは8bit幅の軽い経路のみにする)。これ無しではeth_rxが93MHz止まり。
sysは音声パス追加時に50→**45MHz**へ変更(50MHzでは収束せず。45MHz×32bit=180MB/sで
GbE線速125MB/sに対しなお十分)。

## 構成

- ターゲット: Colorlight i5(ECP5 LFE5U-25F-6BG381C + GbE PHY ×2)+ 拡張基板
- フレームワーク: [LiteX](https://github.com/enjoy-digital/litex) + [LiteEth](https://github.com/enjoy-digital/liteeth)
  - LiteEth の UDP/IP コアはハードウェア実装(データパスにCPU不介在)なので、
    「ADC→ラインFIFO→UDP送出」を全てゲートウェアで完結できる
- 参考実装: [enjoy-digital/colorlite](https://github.com/enjoy-digital/colorlite)
  (5A-75B 上の LiteEth UDP/Etherbone デモ。CRG・PHY 配線はこれに倣う)

## ネットワーク設計(2026-07-26 決定)

- **MAC**: 基板のEUI-48 EEPROM(24AA025E48 ×2、0x50=ETH0/0x51=ETH1)から起動時に
  ※この ETH0/ETH1 は**0基点で litex の eth index と一致**しており、基板シルクの
  **LAN0 = 0x50 / LAN1 = 0x51**。i5モジュールの印刷 ETH1/ETH2(1基点・逆順)とは別物
  読み出す(グローバル一意)。**実装済み**(2026-09-08)。0x50 が応答しなければ 0x51 を試し、
  どちらも駄目ならローカル管理アドレス `02:52:43:58:00:01` へ落ちる。
  読み出し結果は CONFIG key 0x06〜0x08 で確認できる
- **IP**: 既定は **MAC から導いたリンクローカル `169.254.<mac[4]>.<mac[5]>`**
  (RFC 3927。第3オクテットは 1..254 に丸める)。**実装済み**(2026-09-08)。
  ★**出荷時に他人のサブネットの住所を名乗らないため。** 従来の 192.168.10.50 は
  利用者が同じ範囲を使っていれば衝突し、基板を2枚繋げば基板同士でも衝突した。
  この構成では**ホスト→ボードはブロードキャスト、ボード→ホストはSUBSCRIBEの
  送信元を学習**するので、IPに求められるのは「衝突しないこと」だけ。
  ★**IPを直接指定する運用はできなくなる**(ホストが169.254のアドレスを持たないため)。
  必要なら EEPROM の設定ページで固定IPを上書きできるようにする(フェーズ3)
- **DHCP**: LiteEth同梱のハードウェアクライアント(`liteeth/core/dhcp.py`、CPU不要)が
  使える。ただし**PC直結ではDHCPサーバがいない**ので、導入するならOSと同じく
  「DHCPを試して駄目ならリンクローカル」の二段構えが要る
- **発見**: アプリがSUBSCRIBE(ANNOUNCE_ONLY)をブロードキャスト → ボードがANNOUNCEを
  ユニキャスト返信(受信は `with_broadcast=True` で対応済み。LiteEthの通常UDP送信パスに
  ブロードキャストの特別扱いが無いため、ボード発ブロードキャストは使わない設計)
- **ストリーム送り先**: SUBSCRIBE送信元に動的設定(step2で実装)。PC側のIP固定は不要になる

## ブリングアップ計画

1. **step0**: LED点滅 + JTAG書き込み確認(`--build --load`)
2. **step1**: 固定ペイロード(ANNOUNCE)のUDP連続送出、PC側で受信確認
   (step2のコードに置き換え済み。ANNOUNCEビーコンとしてstep2にも含まれる)
3. **step2**: テストパターン生成器 + プロトコルv0のLINE/MODEパケタイザ + SUBSCRIBE購読
   (**コード実装済み・シミュレーションでPC側実装とビット一致を検証済み**。
   実機での `receiver --subscribe` 表示確認が残タスク)
4. **step3**: SODIMM I/O にTVP7002ブレークアウトを接続、実信号キャプチャへ
   (DATACLKのクロック対応ピン割当は hardware/adc-frontend の J4=F2/PCLKT7_0 で確定済み)。
   **ライン断片化の実装が必要**: step2のパケタイザは1ライン=1パケット前提
   (768px RGB888 = 2324B > MTU1500。クライアント側は断片化受信を
   768×512@55.46/533Mbpsで検証済みなので、ゲートウェア側のみ)。
   **インターレース対応**: TVP7002のFIDOUT(フィールド識別)はJ4のB2に配線済み。
   規約は protocol-v0.md で確定(line=フルフレーム行・frame=フィールドごと+1、
   受信側は無修正でweave合成になることを検証済み)。ゲートウェアは
   FIDOUTから行番号 2n+field を計算してFIELD_ODDフラグを立てるだけ
5. **step4(音声+CONFIG)**: **コード実装済み・sim検証済み**(retrocastx_audio.py)。
   - I2Sキャプチャ×2: MCLK 12.288MHz(F1/PCLKC6_1)="aud"ドメイン、BCK/LRCK分周
     生成、DOUT(F3/J4)から上位16bit取得、AsyncFIFOでsysへ。PCM1808波形モデルで
     ビット一致検証(sim_audio.py)
   - S/PDIFデコーダ(E4): "spdif" ドメイン(3×sys = 135MHz)でBMC復号。32k〜176.4kHz
     (192kHz は非対応。復号はできるが、光部品が仕様外で落とす)。
     物差しは直近256エッジの最長パルス(=3UI)を High/Low 別に持つ。プリアンブル
     B/M/W判別、レート実測。各レートとパルス幅の歪み、途中のレート切替で
     ビット一致検証(sim_audio.py)
   - AUDIOパケット送出(ソース別FIFO、複数同時可)+ CONFIG受信/応答
     (音声マスク・ArgusX仮レジスタ)を統合sim(sim_stream.py シナリオC)で検証
   - 実機残タスク: TVP7002のI2C初期化、ArgusX宛CONFIGのI2C中継(仮レジスタを置換)、
     MAC EEPROM(24AA025E48@0x50)の起動時読み出し→MAC設定(読めなければLAAへ
     フォールバック。Ethernetの有効化をEEPROM読了まで保留する)

## ツールチェーン(macOS)

```sh
# オープンソースFPGAツール一式(yosys / nextpnr-ecp5 / prjtrellis / openFPGALoader)
brew install yosyshq/tap/oss-cad-suite   # または GitHub Release のバイナリを展開してPATHへ

# LiteX(専用venv推奨)
python3 -m venv ~/litex-env && source ~/litex-env/bin/activate
pip install meson ninja
wget -O litex_setup.py https://raw.githubusercontent.com/enjoy-digital/litex/master/litex_setup.py
mkdir -p litex-src && cd litex-src
python3 ../litex_setup.py --dev --init --install    # ★--dev を必ず付ける
```

### ★`--dev` を必ず付けること

`litex_setup.py` は起動時に**自分自身と `litex_repos.py` を upstream の master で
無条件に上書きする**。`litex_repos.py` は各リポジトリを sha1 で固定している
このリポジトリの管理対象ファイルなので、`--dev` を付けずに走らせると**固定が
丸ごと消えて、次のビルドが別バージョンの LiteX で行われる**。

`--dev` は自動更新を止めるフラグで、`GITHUB_ACTIONS=true` のときは clone URL を
SSH に書き換えない作りになっているため、CI でもそのまま使える。

固定を今の環境で取り直したいときは:

```sh
cd litex-src && python3 ../litex_setup.py --dev --freeze --freeze-output=../litex_repos.py
```

### ★タイミングはビルドの成否で分からない

LiteX は nextpnr に `--timing-allow-fail` を渡すので、**タイミング違反でもビルドは
成功する**。しかも eth_rx(125MHz要求)や sys(45MHz要求)は配置シード次第で通ったり
落ちたりする(`retrocastx_stream.py` の `--seed` のコメント参照)。

★**見るのは「ルーティング後の最終値」**。nextpnr は Max frequency を2回出し、
**配置後の見積りは通っているビルドでも普通に FAIL している**。ログを頭から grep すると
健全なビルドを落とす(CI の初回実行で実際に踏んだ: crg_clkout は見積り 44.62MHz FAIL、
最終 55.27MHz PASS)。クロックごとに最後の報告を見ること。

CI(`.github/workflows/gateware-release.yml`)はこれを自動で検査して落とす。
判定結果はジョブサマリに表で出る。

### シードを振るのは `tools/build_closed.sh`

タイミングが閉じるまで nextpnr のシードを振る。最初に試すのは
`tools/closed_seed`(前回のリリースで CI が閉じたシード。CI がリリースのたびに
書いて main にコミットする)。外れのシードは配線が収束せず回り続けることがあるので、
1シードに上限(`SEED_TIMEOUT`、既定 900 秒)を付けて次へ進む。
シードはコア数ぶん(上限4、`JOBS` で変更可)**並列に回し、最初に閉じたもの**を採る。
1つずつ試していた頃は外れの数 × 900 秒がそのまま待ち時間になり、gw-v1.8.0 の
タグビルドは外れ4つでビルドだけ65分かかった。

★**手元で閉じたシードを CI に持ち込んでも効かない。** oss-cad-suite の版を
揃えても、macOS arm64 と CI の Linux x64 では配置が別物になる(同じ seed 6 が
手元 eth_rx 132.89MHz、CI 121.60MHz)。手元で試した `.bit` とリリースの `.bit` は、
論理が同じでも配置は違うものになる。

## リリース

`gw-vX.Y.Z` の注釈付きタグを push すると、`gateware-release.yml` が

1. 固定した LiteX + oss-cad-suite でビルド
2. タイミング検査(`FAIL at` があれば落とす)
3. WebUSB フラッシャのシミュレータに通す
4. GitHub Release を作成して `.bit` を添付
5. 同じ `.bit` を main の `docs/flash/bitstreams/` に commit し `manifest.json` を更新

まで行う。5 まで済むと <https://kunichiko.github.io/RetroCastX/flash/> の一覧に出て、
ブラウザから焼けるようになる。

```sh
git tag -a gw-v0.9.0 -m "gw-v0.9.0: タイトル

タグの注釈メッセージが Release の本文と、フラッシャの一覧の説明文になる。"
git push origin gw-v0.9.0
```

★**前置きの `gw-` は必須。** Viewer のリリース(`viewer-release.yml`)が `v*.*.*`
で走るので、素の `v0.9.0` を打つと両方動いてしまう。

タグを打たずに CI のビルドだけ試したいときは、Actions から
`Gateware Release` を手動実行する(既定では Release も docs/ への配置もせず、
成果物は artifact から取れる。`seed` も指定できる)。

## ビルド・書き込み(ボード入手後)

```sh
python3 retrocastx_stream.py --build            # bitstream生成
openFPGALoader -b colorlight-i5 build/colorlight_i5/gateware/colorlight_i5.bit   # SRAMへロード(揮発)
openFPGALoader -b colorlight-i5 -f build/... # SPIフラッシュへ書き込み(元のLED受信カードFWは事前に --dump-flash で退避推奨)
```

## メモ(調査結果より)

- i5 の SODIMM エッジは約100本のI/OがバッファなしでFPGA直結(5A-75Bと違い改造不要)
- ピクセルクロック(TVP7002のDATACLK、最大~80MHz)は**クロック対応ピン(GPLL入力)**に
  割り当てること。拡張基板のピン引き出しとBG381ピンアウトの照合が必要(未実施)
- GbE PHY は RGMII。LiteEth の `LiteEthPHYRGMII` を使用(litex-boards の colorlight_i5 ターゲット参照)
