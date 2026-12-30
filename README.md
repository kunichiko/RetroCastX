# RetroCastX

<img src="client/packaging/AppIcon.png" alt="RetroCastX" width="128" align="right">

レトロPC(X68000 / PC-98 など)のアナログRGB信号を、フレームバッファレスで PC/Mac に伝送・表示するプロジェクト。
iPhone / iPad でも表示できます。

📖 **[ユーザーマニュアル](https://kunichiko.github.io/RetroCastX/manual/)** — つなぎ方、Viewer の使い方、困ったとき

📥 **Viewer の入手先**(どれも無料)

| OS | 入手先 |
|---|---|
| macOS / Windows / Linux | [GitHub の Releases](https://github.com/kunichiko/RetroCastX/releases) |
| iPhone / iPad(iOS / iPadOS 16.0 以降) | [App Store](https://apps.apple.com/jp/app/retrocast-x/id6832254926) |
| Android(試作) | [GitHub の Releases](https://github.com/kunichiko/RetroCastX/releases) の APK |

ボードが無くても、iPhone / iPad 版と Android 版は一覧の「デモ」で画面と操作を試せます。

```
Retro PC ──アナログRGB──▶ ADC(TVP7002) ──24bit+PCLK──▶ FPGA(ECP5) ──UDP/GbE──▶ PC/Mac(再構成・表示)
```

## 設計思想

一般的なアップスキャンコンバータは変換器内でフレームバッファを構築し標準的なHDMI信号に整形するため、
機種固有のタイミング情報が失われ、遅延・モード切替時のブラックアウト・価格の問題が生じる。

RetroCastX は「変換器は馬鹿に徹し、知性はPC側に置く」:

- ADC でドットクロックを再生してサンプリングした**生のピクセルデータを、タイミング情報ごと**
  「1パケット≒1ライン」の UDP で送出する(FPGA はラインFIFO程度しか持たない)
- フレームの再構成・スケーリング・表示は PC/Mac 側で行う

これにより:

- **生タイミング保存**: VRR対応モニタなら 55.46Hz(X68000)等の非標準リフレッシュをそのまま表示可能
- **モード切替の無切断追従**: ゲーム中の解像度切替もヘッダ通知で追従
- **真のロスレス**: 8bit で取得し PC 側でパレット吸着(X68000 は本来 RGB 各5bit)
- **低遅延**: サブフレーム(ライン単位)伝送
- **安価**: フレームバッファ用メモリも高度な画像処理も変換器側に不要

## 接続早見表

どの機種を、RetroCastX のどの端子につなぐかの一覧です。
「入力」の番号は、Viewer の「入力」で選ぶ端子(入力1〜4)です。「確認済み」と書いていない行は、実機では
まだ確かめていません(つなぎ方の目安です)。

| 機種 | 信号種別 | 接続先 | 入力 | 備考 |
|---|---|---|---|---|
| **家庭用ゲーム機** | | | | |
| 初代ファミコン | RF | **未対応** | — | RF(アンテナ線)の入力はありません |
| AV仕様ファミコン | コンポジット | RCA(黄) | **1** | |
| PlayStation / PS2 | コンポジット | RCA(黄) | **1** | PS2 で確認済み |
| PlayStation / PS2 | S端子 | ミニDIN4 | **1** | PS2 で確認済み。コンポジットよりくっきり映ります |
| PS2 | コンポーネント | RCA(黄・青・赤) | **1** | PS2 で確認済み。緑(Y)のプラグは黄の端子に挿します。480i / 480p まで |
| PlayStation / PS2 | RGB21 | ミニDIN8 | **2** | RGB21 → ミニDIN8 変換を使います |
| その他(スーパーファミコン、セガサターンなど) | コンポジット / S端子 | RCA(黄) / ミニDIN4 | **1** | |
| その他(スーパーファミコン、セガサターンなど) | RGB21 | ミニDIN8 | **2** | RGB21 → ミニDIN8 変換を使います |
| **パソコン(アナログRGB)** | | | | |
| MSX | RGB21 / 8ピンDIN | ミニDIN8 | **2** | MSX turboR(8ピンDIN → ミニDIN8 の自作ケーブル)で確認済み |
| X68000 | RGB15 | D-SUB15 | **3** | 確認済み。音声も同じケーブルで入ります |
| PC-9801 / PC-9821 | RGB15 | D-SUB15 | **3** | |
| PC-8801(アナログRGB) | RGB15 | D-SUB15 | **3** | |
| FM TOWNS | RGB15 | D-SUB15 | **3** | |
| VGA 互換機 | VGA(3列15ピン) | D-SUB15 | **3** | 確認済み。そのままでは挿さらないので、3列 → 2列の変換ケーブルが要ります |
| **パソコン(デジタルRGB)** | | | | |
| PC-6001mkII / mkIISR | デジタルRGB → RGB21変換 | ミニDIN8 | **2** | 変換器でアナログRGB + CSYNC にします(※1) |
| PC-6001mkII / mkIISR | デジタルRGB(直接) | 10ピンヘッダ | **4** | 変換ケーブルは自作(※2)。機種は「PC-6001mkIISR」を選びます |
| PC-8801 / X1 など | デジタルRGB → RGB21変換 | ミニDIN8 | **2** | 変換器でアナログRGB + CSYNC にします(※1) |
| PC-8801 / X1 など | デジタルRGB(直接) | 10ピンヘッダ | **4** | 変換ケーブルは自作(※2)。選べる機種は「PC-8801 (15kHz)」で、X1 などの設定はまだありません |
| **アーケード基板** | | | | |
| アーケード | アナログRGB(CSYNC) | ミニDIN8 | **2** | 負極性の CSYNC だけ受けられます。映らないときは次の行のつなぎ方を試してください |
| アーケード | アナログRGB(CSYNC、TTL) | D-SUB15 | **3** | マッピー系の信号で確認済み。CSYNC を HSYNC のピンに入れ、VSYNC は空けます。機種は「汎用」ではなく「アーケード」から選びます |
| アーケード | アナログRGB(HSYNC / VSYNC、TTL) | D-SUB15 | **3** | NAOMI など、同期が別々に出ている基板 |
| アーケード | デジタルRGB → RGB21変換 | ミニDIN8 | **2** | 変換器でアナログRGB + CSYNC にします(※1) |
| アーケード | デジタルRGB(直接) | 10ピンヘッダ | **4** | 変換ケーブルは自作(※2)。色の線が R/G/B/I の4本までで、HSYNC / VSYNC が別々の基板に限ります。アーケード用の機種設定はまだありません |

- **※1** デジタルRGB の色の線(5V の TTL)を、入力2・入力3 の R/G/B に直接つながないでください。
  アナログRGB の信号レベルに変換してからつなぎます。
- **※2** 入力4 は、どの機種でもまだ実機で映したことがありません(シミュレーションで確かめた段階です)。
  5V の TTL のままつなげます。音声の線は無いので、音声は入力1 の RCA(白・赤)などに別につなぎます。
  ピン配置は [デジタルRGB入力](hardware/adc-frontend/README.md#デジタルrgb入力ttl-rgbi--hsvs) にあります。
- **入力3 のピン配置は X68000 に合わせています**(1 = R、3 = G、5 = B、10 / 11 = 音声 L / R、
  14 = HSYNC、15 = VSYNC)。同じ15ピンでも並びの違う機種があるかもしれないので、
  つなぐ前に機種側のピン配置を確かめてください。

うまく映らないときや、表に無い機種をつなぐときは、次の資料を見てください。

- [入力2・入力3の使い分けについて](docs/rgb-input-guide.md) — アナログRGB の機種を入力2・入力3の
  どちらにつなぐか。うまく映らないときのつなぎ方も
- [入力4(デジタルRGB)のケーブル](docs/digital-rgb-cable.md) — ケーブルを自作するときのピン配置図
- [Viewer の入力端子と機種](client/README.md#入力端子と機種プロファイル) — 端子ごとに選べる機種

## リポジトリ構成

```
docs/
  rgb-input-guide.md  入力2・入力3の使い分け(利用者向け)
  digital-rgb-cable.md  入力4 のケーブルのピン配置(利用者向け)
  protocol-v0.md    伝送プロトコル仕様 v0(ドラフト)
  research/         部品・ボード調査レポート
gateware/           FPGA側(LiteX / Colorlight i5)※sim検証済み、実機未検証
hardware/           ADCフロントエンド基板(Atopile、HAT形式)
host/python/        PC側リファレンス実装(送信シミュレータ・受信・検証)
client/             ビューアアプリ(Rust + eframe/egui、Mac/Win/Linux/iOS/Android)
client/devsim/      ダミーデバイス(ボードの代役。持っていない機種の信号で Viewer を試す)
```

## クイックスタート(ハードウェア不要)

送信シミュレータと受信器をループバックで動かす:

```sh
cd host/python
python3 -m retrocastx.tests.test_loopback   # プロトコルのE2E検証
python3 -m retrocastx.tests.test_videoin    # コンポジットの波形解析(合成波形で検証)
python3 -m retrocastx.tests.test_ntsc       # NTSC復調(合成6色で真値と照合)
python3 -m retrocastx.sender_sim &          # テストパターンをUDP送出
python3 -m retrocastx.receiver --dump out   # 受信して out/frame_NNNN.ppm に保存
```

## ハードウェア(フェーズ1〜2 想定)

| 役割 | 部品 | 備考 |
|---|---|---|
| FPGAボード | Colorlight i5 + 拡張基板 | ECP5-25F、GbE PHY ×2、SODIMM I/O 直結 |
| ADC | TI TVP7002 | OSSC と同一。15/24/31kHz 実証済み。ブレークアウト自作 |
| 参考回路 | [marqs85/ossc_pcb](https://github.com/marqs85/ossc_pcb) | アナログ入力段・TVP7002 周辺 |

調査の詳細は `docs/research/2026-07-25-hardware-survey.md` を参照。

## ステータス

- [x] 構想・部品調査
- [x] プロトコル v0 ドラフト(映像 LINE/MODE + 音声 AUDIO + 発見/購読 + CONFIG)
- [x] PC側リファレンス実装(シミュレータ + 受信器)
- [x] LiteX ゲートウェア step2(テストパターン送出+購読) — sim検証・ビットストリーム生成済み
- [x] TVP7002 ブレークアウト設計(音声3系統・ArgusX制御含む、電気設計検証まで)
- [x] ビューアアプリ雛形(Rust + eframe、sender_sim相手にE2E確認済み)
- [ ] ゲートウェア実機動作(ボード入手待ち)
- [ ] 基板発注(atopile部品API復旧後にフットプリント紐付け)
- [ ] 音声キャプチャ(gateware step4)・音声再生(client)
- [ ] 実機キャプチャ(X68000 / PC-98)

## ライセンス

ディレクトリごとに異なります。

| 対象 | ライセンス |
|---|---|
| `gateware/` `client/` `host/` | [Apache License 2.0](LICENSE) |
| `hardware/` | [CERN-OHL-S-2.0](hardware/LICENSE)(強い相互性のオープンハードウェアライセンス) |
| `docs/` | [CC BY-SA 4.0](docs/LICENSE) |

`hardware/` の CERN-OHL-S-2.0 は、**この設計を元に製品を作って頒布・販売する場合、
改変を含む設計一式(Complete Source)を公開し、製品または同梱文書に入手先を明記する**
ことを求めます。個人が自分用に作る分にはこの義務は発生しません。

ライセンスの対象外となるファイル(部品メーカーのデータシート、ベンダー由来の
KiCad シンボル・フットプリント等)については [NOTICE](NOTICE) を参照してください。

### 商標

**"RetroCast X"**(正式名称)および **"RetroCastX"**(ファイル名・識別子・
ハッシュタグ等で用いる短縮形)の名称、ロゴ、アイコン、基板シルク上のブランド
表記は、上記いずれのライセンスの許諾範囲にも含まれません
(Apache License 2.0 第6条)。空白の有無・大文字小文字の違いを問いません。

フォークや派生ハードウェアを頒布する場合は、別の名称を用いてください。

### ハードウェアの製造を検討されている方へ

本設計に基づくハードウェアの製造・頒布を計画されている場合、事前にご一報
いただけると嬉しいです。**ライセンス上の義務ではありません**が、既知の問題や
実装上の落とし穴を共有できますし、改善を上流に取り込める場合もあります。

## コントリビューション

歓迎します。手順と DCO(Signed-off-by)については [CONTRIBUTING.md](CONTRIBUTING.md)
を参照してください。特に**手元の実機での動作報告**が助かります。
