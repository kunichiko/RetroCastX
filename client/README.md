# RetroCast X(Viewer / クライアントアプリ)

Rust + eframe/egui(wgpuバックエンド)のクロスプラットフォーム・ビューア。
Mac/Windows/Linux と iOS / Android を単一コードベースでカバーする。iOS 版は
[App Store](https://apps.apple.com/jp/app/retrocast-x/id6832254926) で配布している。Android 版は試作(下記)。

```sh
cargo run --release                     # SUBSCRIBEをブロードキャストして実機ボードを受信
cargo run --release -- --board 192.168.10.50   # ボードIP指定
cargo run --release -- --no-subscribe   # 受け専用(sender_sim相手はこれ)
cargo run --release -- --fullscreen     # 低遅延フルスクリーン(下記、ESCで終了)
cargo run --release -- --fullscreen --vsync  # 同、リフレッシュに合わせる(ティアリング無し。60Hzで画面中央 約16ms→約38ms)
cargo run --release -- --fullscreen --sync-multiple 4  # 実験: 信号の4倍で可変リフレッシュのモニタに同期(macOS。下記)
cargo run --release -- --headless 5 --no-subscribe  # GUIなしで受信統計のみ(検証用)
cargo test                              # プロトコル/アセンブラのユニットテスト
```

## Windows で使うときのおすすめ設定: NICの受信バッファー

**既定のままだとパケットを1〜6%落とすことがある**(映像に穴、音が途切れる)。
それでも落ちるときは、ジャンボフレームとまとめ送り(下)を足す。Intel NIC の
`受信バッファー`(受信記述子リング)の既定 **256** が RetroCastX のパケットレート
(31kHz等倍で約35,000 pkt/s)に足りない。管理者PowerShellで:

```powershell
Set-NetAdapterAdvancedProperty -Name 'イーサネット' -RegistryKeyword '*ReceiveBuffers' -RegistryValue 2048
```

実測(同じ機械・同じ線): **256 → lost 1.7%**(間引き2で帯域1/3にしても落ちる)、
**2048 → lost 0.0013%**(等倍316Mbps、audio underruns 0)。

**ジャンボフレーム + まとめ送り**(「通信」の2つのチェック。対応するゲートウェアが要る)なら、
パケット数が 1/6〜1/9 に減り(31kHz)、負荷をかけても 256 / 512 / 2048 のどれでも 3 回とも lost 0
だった(まとめないと 256 と 512 は 3/3 回、2048 は 2/3 回落ちた。I219-LM、約540Mbps、
2026-12-28)。両方が実際に効いているあいだは、バッファーが小さくても警告しない。

`SO_RCVBUF`(Viewerは64MB確保する)を増やしても効かない。捨てているのは
ソケットバッファではなく**その手前のNICドライバのリング**だから。切り分けは
`Get-NetAdapterStatistics -Name 'イーサネット' | fl ReceivedDiscardedPackets,ReceivedPacketErrors`
で、**errors≒0 なのに discards が大きい**ならこれ。詳細は
[docs/design-notes.md](../docs/design-notes.md)。

**アプリが自分で気付いて知らせる**(`src/netcheck.rs`)。README を読まなくても
分かるように、**映像が5秒ほど流れてからモーダル**を出し、パネルの「診断」にも警告とコピー
できるコマンドを残す。二段構え:

1. **設定を読む。** ボードのIPから `GetBestInterfaceEx` で経路上のNICを引き
   (全アダプタを見ると Wi-Fi と有線が両方生きている機械で誤判定する)、
   LUID → GUID → レジストリの `*ReceiveBuffers` を読む。**読むだけなので管理者
   権限は不要**(実機の ACL は `BUILTIN\Users: ReadKey`)
2. **実測のロスを見る。** `*ReceiveBuffers` は NDIS の advanced property で、
   **ドライバが公開していなければ存在しない**。実機の15アダプタのうち持っていたのは
   Intel の有線だけで、TP-Link の Wi-Fi は持っていなかった。**無いことを「小さい」と
   扱うと嘘の警告になる**ので、その場合は黙って実測のロス率だけで判断する

**モーダルを出すのは設定チェックのときだけ。** 実際に設定を読んでいて
`Unsupported` / `Unknown` では絶対に出さないので、誤警告の経路が無い。しかも
直せば二度と出ない一度きりの修正で、放置すると確実に映像に穴が開く。
一方ロス率ベースの警告は**推定なうえセッション中に発火する**ので、プレイ中に
割り込ませずパネル内だけにしてある。

管理者権限が無くて直せない人に毎回出すのは敵対的なので「今後表示しない」
(設定の `netcheck_muted`)を用意した。**パネル内の表示は消さない** — 直したく
なったときに情報ごと消えていると困る。`--fullscreen` は UI 層が無いので
stderr にしか出せない。

ボードが見つかる前でも判定する(SUBSCRIBE の宛先で経路を引く)。**ボード発見を
待つと、新規の機械でいちばん警告が要る場面で黙ってしまう。**

`--netcheck <ボードのIP>` で GUI なしに結果だけ見られる。実機(Windows 11 26200)
で4通りとも確認済み: Intel有線 → `Known{2048}`「足りています」、同じNICを一時的に
256 にすると「小さすぎます」+ アダプタ名を埋めたコマンド、TP-Link Wi-Fi →
`Unsupported`、Bluetooth PAN → `Unknown`。値は **REG_SZ の文字列**で入る
(DWORD 決め打ちでは読めない)。

一時変更の検証は `Set-NetAdapterAdvancedProperty ... -NoRestart` で行う。
レジストリだけ書いてドライバを再起動しないので、**リンクが落ちず**(SSH越しでも
切れない)実際の受信性能も変わらないまま、読み取り側の判定だけ確かめられる。

sender_sim を相手にした動作確認:

```sh
(cd ../host/python && python3 -m retrocastx.sender_sim --pixfmt rgb555) &
cargo run --release -- --no-subscribe
```

## 配布(GitHub Actions)

`.github/workflows/viewer-release.yml` が Mac/Windows/Linux/iOS/Android のビルドと配布をする。
構成は MimicX-app の `release-build.yml` に倣ってあり、**Secretsの名前も同じ**なので
同じ証明書とAPIキーをそのまま設定できる。

| きっかけ | すること |
|---|---|
| タグ `v1.2.3` を push | Releaseを作り配布物を添付。macOSは署名+公証+staple。iOSは App Store Connect へ上げる(審査への提出は手作業。[docs/mobile.md](../docs/mobile.md) の 4.5) |
| main へのPR | `cargo test` + 全OSのビルドのみ(署名も公証もしない) |
| 手動実行(Actions画面) | プラットフォームを選んでビルド。Releaseは触らない |

**バージョンの正は `client/Cargo.toml`。** タグと食い違っていたら `prepare` で止まる
(`v0.2.0` を打つなら先に `version = "0.2.0"` にしてコミットする)。

必要な Secrets(**RetroCastXリポジトリにも登録が必要**。リポジトリのSecretsは
他リポジトリから見えないので、MimicX と同じ値をコピーする):

| Secret | 用途 |
|---|---|
| `MACOS_CERTIFICATE_BASE64` | Developer ID Application 証明書(.p12)のbase64 |
| `MACOS_CERTIFICATE_PASSWORD` | その .p12 のパスワード |
| `KEYCHAIN_PASSWORD` | CI上に作る一時キーチェーンのパスワード(任意の文字列) |
| `APPSTORE_ISSUER_ID` / `APPSTORE_KEY_ID` / `APPSTORE_PRIVATE_KEY` | 公証(notarytool)と iOS のアップロードに使う App Store Connect APIキー |

iOS と Android の署名に使う Secrets は [docs/mobile.md](../docs/mobile.md) の 4.5 にある。

Secretsが無くてもビルドは通り、**未署名**の `...-unsigned.zip` ができる(フォークや
PRのため)。ただし**タグからのリリースだけは署名必須**で、無ければエラーで止まる。

成果物:

    RetroCastX_macos-<version>.zip          「RetroCast X.app」universal(arm64+x86_64)、署名済み
    RetroCastX_windows-<version>.zip        RetroCastX.exe + README-first.html
    RetroCastX_windows-setup-<version>.exe  同じ中身のインストーラ(Inno Setup、未署名)
    RetroCastX_linux-x86_64-<version>.tar.gz   Linux(x86-64)
    RetroCastX_linux-aarch64-<version>.tar.gz  Linux(ARM64)
    RetroCastX_android-<version>.apk        Android(arm64)

iOS の `.ipa` は Release に添付せず、App Store Connect へ上げる。

macOSの `.app` は `packaging/macos/bundle.sh` が組み立てる。**CIのYAMLにロジックを
置かず**スクリプトにしてあるので、手元で同じものを作って試せる:

```sh
cargo build --release
packaging/macos/bundle.sh target/release/retrocastx-viewer 0.1.0 0 /tmp/out
open "/tmp/out/RetroCast X Dev.app"
```

**手元で作ると開発版になる**(`jp.ohnaka.RetroCastX.dev`、「RetroCast X Dev」)。
MimicX と同じ使い分けで、配布版(`jp.ohnaka.RetroCastX`)と並べて入れられる。
本番版の ID で作るのは CI だけで、`APP_IDENTITY=prod` を付けて呼んでいる
(iOS / Android のスクリプトも同じ)。なお macOS の設定ファイル
(`~/.config/retrocastx/`)は ID ではなく固定の場所なので、両者で共有される。

**Windowsはインストーラ版も作る**(`client/packaging/windows/retrocastx.iss`、
Inno Setup 6。`windows-latest` に preinstall されている)。中身は zip と同じで、
違いは**固定パスへ入る**ことだけだが、そこに意味がある:

> Windowsのファイアウォール/ローカルネットワークの許可は**実行ファイルのパス
> 単位**なので、zip を展開する場所を変えたり exe を置き換えたりするたびに
> 許可を聞かれ、**許可するまで映像が来ない**(数秒間まったく反応が無いように
> 見える)。インストーラなら次回以降その入れ替わりが起きない。

zip とインストーラで中身が食い違わないよう、**組み立ては1か所**(ワークフローの
`Package zip` が作る `dist/RetroCastX`)にして、ISCC はそれをそのまま入れる。
`AppId` の GUID は**一度決めたら変えない**(アップグレード判定とアンインストール
の識別が壊れる)。手元で作るときは .iss 冒頭のコメントの手順で。

**macOS はアイコンに角丸マスクをかけない。** 丸みも余白も素材側で作る決まりなので、
`make-icons.sh` は Apple の配置規則(1024の画布に本体824×824、角丸半径185.4、周囲は
透明)に合わせて `.icns` を作る。全面ベタのまま入れると **Dock で四角いアイコンに
なる**(Finderは小さく表示するので黒い角に気づけない。実際これで一度作り直した)。

**Windows も同じ絵を使う**(見た目を揃える方針)。Windowsのアイコンは全面ベタが
普通なので、他のアプリと並ぶと1割ほど小さく見える。全面ベタに戻したくなったら
`make-icons.sh` の ico / PNG の生成元を master に変えるだけでよい。

アイコンは `packaging/AppIcon.png`(1024×1024)が master で、そこから
`packaging/make-icons.sh` が3つを作る。**生成物もコミットしてある**(CIに画像変換
ツールを入れない方針。作り直したときは一緒にコミットする):

    packaging/macos/AppIcon.icns    .app に入る(bundle.sh が拾う)
    packaging/windows/AppIcon.ico   exe に埋め込む(build.rs が拾う)

Windows版はコンソール窓を出さずに起動する(`#![windows_subsystem = "windows"]`)。
コンソールから起動したときだけ `AttachConsole(ATTACH_PARENT_PROCESS)` で親の
コンソールへ出力を戻すので、`--headless` の表示は失われない。

**ただしスクリプトから呼ぶときは待たせること。** GUIサブシステムの実行ファイルは
シェルが終了を待たないので、`& exe --netcheck ...` や `cmd /c exe > log` では
**出力が間に合わず空になる**(実機でこれに引っかかった。exit code は 0 なので
気付きにくい)。PowerShell なら:

```powershell
Start-Process -FilePath .\RetroCastX.exe -ArgumentList "--netcheck","192.168.11.50" `
              -Wait -NoNewWindow -RedirectStandardOutput out.log
```

**exeへの埋め込みだけではタスクバーに出ない。** winit はウィンドウクラスを
`hIcon: 0` で登録し、`window_icon` が `None` なら明示的にアイコンを外すので、

    Explorer のファイルのアイコン → exe に埋め込んだリソース(build.rs)
    タイトルバー / タスクバー     → 実行時に設定する(src/appicon.rs)
    macOS の Dock                → .app の CFBundleIconFile(bundle.sh)

の3つが別経路になる。実行時用に `packaging/AppIcon-256.png` を埋め込んでいる
(1024pxを毎起動デコードするのは無駄なので256px)。

macOS で Dock が既定アイコンのままなら、**アイコン無しの版を一度起動したときの
キャッシュ**が残っている:

```sh
touch "/path/to/RetroCast X.app" && killall Dock
```

未対応(必要になったら):

- **Windowsの署名**: 証明書が無いので未署名。SmartScreenの警告は同梱の
  README-first.html で案内している
- **ゲートウェア/Python側のCI**: このワークフローはViewerだけを見る

## iOS / Android

同じコードを iPhone / iPad / Android 向けにもビルドできる。

- **iOS**: 2026-12-31 から [App Store](https://apps.apple.com/jp/app/retrocast-x/id6832254926) で
  公開している(最初の版は 1.5.1)。掲載文・審査メモ・画像は
  [packaging/ios/store/](packaging/ios/store/metadata.md)
- **Android**: 試作。APK を GitHub の Releases に添付している(Google Play には出していない)

検討の経緯、実測、まだ確かめていないこと、リリースの手順は
[docs/mobile.md](../docs/mobile.md)。

iOS(Xcode のプロジェクトは使わない。`bundle.sh` が .app を組んで署名する):

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
IPHONEOS_DEPLOYMENT_TARGET=16.0 cargo build --release --target aarch64-apple-ios-sim
packaging/ios/bundle.sh target/aarch64-apple-ios-sim/release/retrocastx-viewer 0.12.0 0 /tmp/out simulator
xcrun simctl install booted "/tmp/out/RetroCast X Dev.app"
xcrun simctl launch --console-pty booted jp.ohnaka.RetroCastX.dev   # stderr がそのまま出る
```

実機向けは `--target aarch64-apple-ios` でビルドし、`device` を指定して
`IOS_SIGN_IDENTITY`(署名ID)と `IOS_PROFILE`(.mobileprovision)を渡す
(`bundle.sh` 冒頭のコメント)。**`IPHONEOS_DEPLOYMENT_TARGET` は Info.plist の
`MinimumOSVersion`(16.0)と揃える。**

Android(Gradle は使わない。NativeActivity に `.so` を入れて SDK のツールで束ねる):

```sh
rustup target add aarch64-linux-android
packaging/android/build-apk.sh /tmp/out        # NDK / build-tools / platforms;android-35 が要る
adb install -r /tmp/out/RetroCastX_android-dev-0.12.0.apk
adb logcat -s RetroCastX                       # eprintln! の出力
```

`apksigner` は Java を使う。jenv などで `java` が壊れているときは
`JAVA_HOME` と `PATH` を Android Studio 同梱の JDK(`.../Android Studio.app/Contents/jbr/Contents/Home`)に向ける。

Android 版は `android/` の別パッケージで、ソースは本体の `src/` をそのまま使う
(`main.rs` を lib のルートにして `android_main` を出す)。本体に `[lib]` を足すと
デスクトップのビルドで本体を2回コンパイルすることになるため。

## 入力端子と機種(プロファイル)

パネルの「入力」では、まず端子(入力1〜4)を選び、次にその端子に繋いだ機種を選ぶ。

| 端子 | 機種 |
|---|---|
| 入力1 ビデオ | コンポジット / S端子 / コンポーネント |
| 入力2 RGB 21ピン | 汎用 / MSX / 複合同期の機種(アーケード・ファミコン・メガドライブ・FM-7 など) |
| 入力3 RGB 15ピン | 汎用 / X68000 / VGA互換 / PC-9801 ほか / 複合同期の機種(入力2 と同じもの) |
| 入力4 デジタルRGB | 汎用 / PC-6001mkIISR / PC-8801 (15kHz) / IBM PC (CGA) / インベーダー系(カラー基板)。どれも実機では未確認 |

機種一覧の「アーケード」から基板を選ぶ。従来の設定は「汎用（複合同期）」で使える。
基板別の設定は実機確認前の仮設定で、手動で選んでから簡易スキャンで位相を合わせる。
IREM M62 は水平16kHz付近ならスパルタンX、15.625kHz付近ならロードランナーを試す。
達人王と魔法大作戦は時計回り270°で表示する。「映像」の「回転」で変更した向きは基板別に保存する。
NAOMI の分離同期は入力3を使う。Gダライアスは水平周期を近似しているため、画面の左右でも輪郭を確認する。

入力2 は複合同期(CSYNC)専用、入力3 は HSYNC/VSYNC が別々の機種と TTL の複合同期を受ける。
機種の同期がどの端子に合うかは [入力2・入力3の使い分けについて](../docs/rgb-input-guide.md)。

- 複合同期の機種(`profiles.rs` の `csync`)は入力2・入力3 のどちらでも選べる。
  ドットクロックと画面モードの表は同じものを使い、入力設定(同期の受け方)だけが端子で
  変わる(入力2 = SOG、入力3 = HSYNC に複合同期の4線)。管面と PLL は端子ごとに覚える
  (本来の端子は機種のキー、もう一方は `famicom-rgb21` のように端子付きのキー)。

- X68000 の 31.5kHz は、768×512 と 512×512 で同期がまったく同じになる。機種が X68000 のとき
  (「汎用」で X68000 と推定できるときも)は、分周を 1104 に固定し、512 ドットの画面を画素から
  見分けて Viewer 側で復元する(「映像」の「768 / 512 ドットの自動判別」。既定でオン)。
  位相は 768×512 の画面で合わせる。文字や輪郭のほとんど無い画面では、直前の判定を保つ。
- X68000 の 15kHz と MSX は、256 ドットと 512 ドットの画面を同じ分周で取り込む。解像度には
  「1140×243 (256ドットモード)」のように、画素の細かさから見分けたモードを添える。左の数字は
  取り込んだサンプル数で、周辺色を含む。絵が少なくて決まらない間はモードを出さない。
- 機種を選ぶと、ドットクロックの候補がその機種の水晶に絞られ、簡易スキャンが速く確実になる。
  「汎用」は全機種の水晶で探す(一覧に無い機種を繋いだとき)。入力4 の「汎用」は
  デジタルRGB の機種の水晶だけで探し、色の方式は 8色から始める。
- 一覧に無い基板は、「同期の調整」の「ドットクロック」に水晶の周波数と分周(またはドット
  クロックそのもの)を入れて合わせられる。1ラインのドット数を実測の水平同期から計算し、
  整数に乗るかどうかも出る。Enter か「この値で合わせる」を押すまでボードには送らない。
- 本体・配信用ウィンドウ・低遅延全画面で **F** を押すたびに、映像を管面の 90% と 100% に交互に合わせる。
  「映像」の「90%」「100%」からも選べる。配信窓と本体の倍率は共通。
  RGB は実測した映像の範囲、コンポジット/S端子は規格の範囲を 100% とする。
- 管面(H幅・H位置・V幅・V位置)と PLL・位相は **機種 × 周波数帯** ごとに覚える。
  31kHz の X68000 で合わせた値が、31kHz の別機種に使われることはない。
- 端子ボタンの点は信号の有無(緑の丸 = あり、灰の丸 = なし、輪 = いまは測れない)。
  選んでいる端子は TVP の fH が安定しているかで判定する。入力3(D-SUB15)は HSYNC を
  FPGA が生のまま数えている(key 0x2A)ので、選んでいなくても分かる。デジタルRGB も同じ。
  入力1・2 は同期が TVP の SOG を通してしか見えず、TVP は1系統ずつしか見られないので、
  選んでいないときは「最後に選んでいたときに信号があった」を緑の輪で出す。
  外付けの検出回路で全端子を測る案は `hardware/adc-frontend/README.md` の
  「次の版への要望: 入力ごとの信号検出」。
- 信号があると、fH から機種を推定して「〜のようです」と出す(勝手には切り替えない)。

### プロファイルのファイル

「プロファイルのファイル」→「いまの調整を書き出す」で、いまの機種の管面と PLL を
テキストに書き出せる。置き場所は設定ファイルの隣の `profiles/`(`viewer.conf` と同じフォルダ)。
このフォルダの `*.txt` は起動時と「読み直す」で読まれ、端子の機種一覧に ★ 付きで出る。

```text
name = FM-TOWNS
port = rgb15            # video / rgb21 / rgb15 / digital
base = x68000           # 水晶の候補と入力設定を借りる組み込みの機種。空なら汎用
author = …
note = …
mon.31 = 0.9200,-0.0600,0.9500,0.0000   # 帯域ごとの [H幅, H位置, V幅, V位置]
bandpll.31 = 1104,12                    # 帯域ごとの [pll_divide, 位相]
```

送ってもらったファイルを正式採用するときは、ファイル末尾のコメントにある
`Preset { … }` を `src/profiles.rs` の機種の `presets` に貼る。

## 構成

- `src/protocol.rs` — プロトコルv0のパース(リファレンスは `host/python/retrocastx/protocol.py`)
- `src/profiles.rs` — 入力端子と機種(水晶・入力設定・初期値)、fH からの機種の推定
- `src/userprof.rs` — ユーザーが作る機種のファイル(書き出し・読み込み)
- `src/settings.rs` — 設定ファイル(`viewer.conf`)
- `src/assembler.rs` — LINE→フレーム再構成(RGBA8出力、ロス/迷子ライン統計)
- `src/receiver.rs` — UDP受信スレッド + SUBSCRIBEキープアライブ(2秒ごと)
- `src/main.rs` — eframe UI(映像表示と、パネルの各部品)
- `src/panel.rs` — 操作パネルの並べ方(ホーム + 詳細の2階層)
- `src/modeswitch.rs` — 映像のモードが切り替わる間は管面を黒にし、途中の帯域を採らない
- `src/remote_input.rs` — MimicX へのキー転送(CoreMIDI SysEx)
- `src/keytap.rs` — 物理キーの取り出し(macOS の AppKit イベント監視)
- `src/netcheck.rs` — NIC受信バッファーの確認(Windows、レジストリを読む)
- `src/android_log.rs` — Android で標準出力/標準エラーを logcat へ流す
- `android/` — Android 版のパッケージ(入口だけ。ソースは `src/` を共有)
- `src/audio_dump.rs` — 受信した音声を WAV に書き出すデバッグ機能(`RCX_AUDIO_DUMP`)

## 管面を録画する(macOS / Windows)

仮想CRTの管面と音声を動画に書く。**信号のコマをそのままの間隔で残す**ので、
55.46Hz の信号は 55.46Hz の動画になり、途中で周波数や解像度が変わっても1本に収まる
(切り替わりの間は黒)。

パネルの「出力・連携」の「● 録画を開始」で始める。録画中は同じボタンが「■ 録画を停止」に
変わり、その下に時間が出る。ほかのページでは、上に時間と「録画を停止」が出る。
窓のタイトルにも「● 録画中」が付く。

- 大きさは配信窓と同じ一覧から選ぶ。録画中は変えられない
- 保存先は既定で macOS が `~/Movies/RetroCastX`、Windows が「ビデオ」の中の `RetroCastX`。
  ファイル名は始めた日時
- 形式は macOS が HEVC の `.mov`、Windows が H.264 の `.mp4`(Windows では HEVC の再生に
  追加の拡張機能が要ることがあるため)
- 窓を最小化しても、ほかの窓の裏に回しても続く。窓を閉じるかアプリを終えると、
  ファイルを閉じてから終わる
- 録画中は低遅延全画面に切り替えられない(アプリを起動し直すので、録画が切れる)

UI を出さずに録るなら(調整と試験用):

```bash
cargo run --release -- --record out.mov --record-size 1440x1080 --headless 30
```

- 長さは `--headless` の秒数(省くと10秒)。既にあるファイルには書かない
- `--record-size` は動画の画素数(偶数。画面の倍率は関係ない)
- `--record-codec` は、macOS が `hevc`(既定。色は 4:2:0)か `prores`(4444、`.mov` だけ)、
  Windows が `h264`(既定)か `hevc`(どちらも 4:2:0、`.mp4` だけ)
- 管面の合わせ方・機種・端子は、その窓番号(`--slot`)の保存済みの設定に従う
- 音声は 48kHz ステレオ(AAC。macOS は 256kbps、Windows は 192kbps。`prores` は無圧縮)。入るのは、
  パネルで鳴らすことにしている系統を系統ごとの音量で混ぜたもの。**全体の音量とミュートは
  効かない**(手元を消音していても入る)。`--no-audio` を付けると無音になる
- 始めてから約1秒は入らない(信号の間隔を見て、絵と音の 0 秒を決めている)
- **Windows では、録画の途中でアプリが強制終了すると、その回のファイルは再生できない**
  (絵と音の時刻を正しく残すため、区切って書く形式を使っていない)
- Windows の N エディションは「メディア機能パック」が要る

コマの重複・抜けと音ずれは、devsim に番号入りの絵と合図の音を出させて測る(ffmpeg が
要る)。合図は番号が 64 の倍数のコマに合わせて鳴る。録画の方に `--audio 0` を付ける
(手元を鳴らしたくなければ `--volume 0` も)。

```bash
cargo run --release -p retrocastx-devsim -- --headless --counter --input rgb15=x68000:0
python3 tools/count_frames.py out.mov
```

パネルのボタンから録ってファイルになるまでは、アプリ内デモのボードで試せる(GPU と OS の
エンコーダが要るので、ふだんの `cargo test` では動かない):

```bash
cargo test --release record_from_panel -- --ignored --nocapture
```

★**devsim を同じ機械で何組も並べて測らない。** PC が追いつかずパケットが落ち、録画の
せいでない抜けが出る(3組並べて再現、2026-12-25)。PC が忙しいだけでも devsim が遅れて
信号を止め、間隔と音ずれが乱れる。Windows 11 では、隠した窓で動かした devsim が
250ms ほど遅れたことがある(ssh から動かすと遅れなかった)。devsim の1秒ごとの行の「遅れ」が 50ms を超えた回は
測り直す。

## 音声を録る(音割れの切り分け)

`RCX_AUDIO_DUMP=パス` を付けて起動すると、再生中の主系統の音声を WAV に書き出す。
書くのは**ボードの ADC が取った値そのもの**で、Viewer の音量やバッファ調整を通る前。
ふつうに遊びながら録れる(音は普段どおり鳴る)。

```sh
RCX_AUDIO_DUMP=$HOME/Desktop/audio.wav cargo run --release
# 配布版なら
RCX_AUDIO_DUMP=$HOME/Desktop/audio.wav "/Applications/RetroCast X.app/Contents/MacOS/retrocastx-viewer"
```

- 16bit ステレオ、レートはボードの送ってきたもの(コンポジット基板は 48kHz)。
- 約1秒ごとにヘッダを書き直すので、途中で落ちても読める。
- 取りこぼしたパケットは詰めて書く。窓を複数開いているときは、最初に音が届いた窓だけ。

**見方**: ±32767(または −32768)に何サンプルも続けて張り付いていたら、ADC の入力が
上限を超えている。Viewer の音量では直せない(基板の入力レベルの問題)。
例: PS2 の RCA 音声が小亀基板 v1.0.1 で割れていた件
([改修手順](../hardware/console-frontend/docs/rework-v1.0.1.md))。
Viewer を使わずに数秒だけ測るなら、`host/python` の `python3 -m retrocastx.audio_dump` でもよい
(こちらは Viewer を閉じておく必要がある)。

## MimicX と組み合わせてリモート操作する(macOS)

映像は RetroCastX、キー入力は MimicX(HIDアダプタのホストアプリ)が実機へ送る。
macOS はフォーカスの無いアプリにキーイベントを配送しないので、RetroCastX の画面を
見ながら操作するには**RetroCastX が受けたキーを MimicX へ転送する**必要がある。
プロトコルの仕様は `docs/mimicx-remote-input.md`。

使い方:

1. MimicX を起動し、アダプタに接続して**キーボード操作画面に入る**
   (リモート入力のハンドラはこの画面が生きている間だけ動く)
2. RetroCastX のパネルの「出力・連携」→「リモート入力」で転送を入れる、または **⌘+Shift+ESC**
3. 転送中は画面左上に赤いバッジが出る。**⌘+Shift+ESC かバッジのクリック**で解除

- 切り替えは **⌘+Shift+ESC**(F12 も受け付ける)。⌘ は X68000 のキーボードに無いので、
  組み合わせにすれば実機へ送りたい打鍵と衝突しない。**ESC 単独は実機の ESC**
  として送られる。
  Shift まで要るのは **⌘+ESC が macOS のシステムショートカットに取られていて
  アプリに届かない**ため(`AppleSymbolicHotKeys` id 73)。別の組み合わせに
  変えるときは、先に取られていないかを確かめること:

  ```sh
  defaults export com.apple.symbolichotkeys - | plutil -convert json -o - - \
    | python3 -c "import sys,json;[print(k, v['value']['parameters']) for k,v in json.load(sys.stdin)['AppleSymbolicHotKeys'].items() if v.get('enabled') and 'parameters' in v.get('value',{})]"
  ```

  出力の `parameters` は `(文字, キーコード, 修飾)`。ESC は 53、⌘ は 0x100000。
- 転送中は Tab / B などの RetroCastX 自身のキー操作もすべて実機へ行く。
  マウス操作(パネルやバッジ)は効いたままなので、キーが届かない環境でも戻れる。
- **⌘ 付きの打鍵は Mac の操作**として扱い、実機へは送らない。転送中でも
  ⌘Q で終了、⌘H で隠す、などがそのまま効く(終了時は全解放が走るので、
  キーが押しっぱなしで実機に残らない)。
- 起動時は必ずOFF(保存しない)。キーが黙って実機へ流れる状態で始まらないように。
- 数値欄(pll_div など)へ打ち込んでいる間は転送を止めて UI に譲る。欄から
  外れれば転送に戻る。
- ゲームパッドは転送しない。MimicX がフォーカス無しでも直接受け取るので、
  転送すると二重入力になる。
- Shift / Control / Option の左右、テンキー、JIS 配列のキー(¥ / ろ / かな /
  英数)も区別して送る。egui のキーイベントはこれらを落とし、修飾キーは macOS
  では keyDown を出さないので、AppKit のイベントを直接見ている(`src/keytap.rs`)。
- `--fullscreen` でも ⌘+Shift+ESC で転送できる。転送中の素の ESC は実機の ESC として
  送るので、終了するには先に ⌘+Shift+ESC で転送を切る。
- 経路の切り分けに `--mimicx-probe`。CoreMIDI の宛先一覧を出し、A を
  押して離すところまでを GUI 無しで試す。
- 「このキーが効かない」ときは `--log-keys`。受け取った物理キーと修飾の状態、
  送る usage を stderr へ出すので、**そもそもアプリに届いていない**のか、
  届いているが転送していないのかが分かる(OS が横取りする組み合わせを疑うとき)。

## 設計メモ

- v0.1 は egui 標準のテクスチャAPIで毎フレーム全面アップロード(512×512なら余裕)。
  **パレット吸着・CRTシェーダ・整数拡大以外のフィルタは egui_wgpu の paint callback
  (自前WGSLシェーダ)へ移行して実装する**(次段)

### VRR / 非標準リフレッシュ(55.46Hz等)の追従 — 検証結果(2026-07-27, Mac mini M4 Pro + 60Hz外部モニタ)

`examples/pace_probe.rs`(専用スレッドからwgpuサーフェスへ直接present)による実測:

| 構成 | present間隔 |
|---|---|
| eframe(ウィンドウ、vsync/no-vsyncとも) | **60Hzに量子化**(winitの再描画スケジューリングがディスプレイリンク駆動) |
| 専用スレッド + Immediate、ウィンドウ表示 | **60Hzに量子化**(コンポジタ律速。latency増でも変わらず) |
| 専用スレッド + Immediate、**フルスクリーン** | **ターゲット追従**: 90Hz指定→11.1ms/89.8Hz、55.46Hz指定→18.03ms/55.4Hz(σ~2.5ms) |

結論: **フルスクリーン(direct-to-display)+専用presentスレッド+Immediate** が
55.46Hz追従の実装形。レトロゲーム全画面用途と合致する。ウィンドウ表示時は
60Hz vsyncのジャダーを許容(それでも実用上は十分)。
再現: `cargo run --release --example pace_probe -- 55.46 --latency 3 --fullscreen`

この構成は `--fullscreen` モード(`src/fullscreen.rs`)として本実装済み:
フレーム到着駆動でpresentし、sender_sim 512×512@55.46Hz RGB555 に対して
**present間隔 18.03ms σ0.7ms = 55.46Hz追従・ロス0** を実測確認(2026-07-27)。
プライマリモニタに全画面表示(不可視ディスプレイ対策でモニタ明示)、
ニアレスト+整数拡大レターボックス、ESC/クローズで終了、統計はstderr。
タイムスタンプ駆動のジッタ平滑化(到着ゆらぎをドットクロック時刻で吸収)は次段。

Windows側は wgpu Immediate が DXGI allow-tearing にマップされるので FreeSync で同様の構成が取れる見込み。
★ただしこれは DX12 のときの話。**wgpu に任せると Windows では Vulkan が選ばれる**
(バックエンドを Vulkan → DX12 の順に数える)ので、**Windows の既定は DX12、
低遅延全画面の frame latency は 1** にしてある(macOS は 3 のまま)。
どちらで動いたかは起動時のログ(`adapter: …` / `fullscreen: adapter …` /
`frame latency …`)に出る。測り比べるときは `RCX_BACKEND=vulkan` と
`RCX_FRAME_LATENCY=3`(PowerShell なら `$env:RCX_BACKEND="vulkan"`)で上書きする。

実測(2026-11-15, Quadro P620 + 60Hz 液晶、低遅延全画面、フォトトランジスタで表示遅延):

| 構成 | 平均 | 最小 |
|---|---|---|
| Vulkan・frame latency 3(以前の既定) | 103.5 ms | 75.0 ms |
| DX12・frame latency 1(今の既定) | 78.6 ms | 66.7 ms |

DX12 では PresentMon で全フレームが `Hardware: Independent Flip`(合成を経ない・
ティアリング可)、present からフリップまで中央値 5.3ms だった。受信〜present の
約 11ms(画面中央)と走査待ち平均 8ms を足しても PC 側は 25ms 前後なので、
残りの 40〜55ms は液晶側(内部処理と応答)と見ている。

**低遅延全画面の「描き方」は Windows も既定 8 分割**(macOS と同じ。パネルの「描き方」)。
1フレームずつだと画面の上端でもフレーム全体(55Hz なら 18ms)が届くのを待つが、
分割すると届いた帯から順に present するので、その待ちが 1/分割数 になる。
PresentMon で 4 / 8 / 16 分割とも present が帯の数どおり出て、全部
`Hardware: Independent Flip` のまま、1回の GPU 時間 0.7〜1.0ms で詰まらないことを
確かめた(Quadro P620)。Immediate なので帯ごとにその場でフリップし、
高リフレッシュ/VRR の液晶ほど効く。保存済みの設定(`fullscreen_slices = 0`)が
あるとそちらが優先されるので、パネルで選び直す。

受信・組立・全画面の描画スレッドは Windows でも優先度を上げる
(`receiver::raise_thread_qos`、THREAD_PRIORITY_HIGHEST。macOS の USER_INTERACTIVE に相当)。

#### ProMotionパネルでの追従確認(2026-08-06, MacBook Pro M5 Pro + 内蔵XDR 120Hz, macOS 26.4)

上記で残っていた「**パネルが実際に追従するか**」をProMotion実機で確認した。

app側(`--fullscreen`, 3024×1898全画面, sender_sim 512×512@55.46Hz RGB555):
**present間隔 18.03ms σ0.7ms = 55.46Hz・ロス0・237Mbps** — 別マシン(M4 Pro)の結果を再現。

パネル側は `MTLDrawable.presentedTime`(実際に画面へ出た時刻)で計測した。
**CADisplayLink と `CGDisplayModeGetRefreshRate` は使えない** — presentedTimeが明らかに
120Hz格子から外れている最中も両者は8.33ms/120Hzを報告し続ける(交差検証済み)。

| 構成 | presentedTime間隔 | 格子 |
|---|---|---|
| vsync + 全力present(基準) | 8.335ms σ1.6 | **8.333ms格子に残差0.000ms** → 素の状態は120Hz(計測器の妥当性確認) |
| vsync + 55.46Hz | 平均18.02ms **σ5.3** | 12.5 / 16.7 / 20.8 / 25.0ms に分散。**4.165ms(240Hz)格子に残差0.007ms** |
| Immediate + 55.46Hz(本実装の経路) | 平均18.00ms σ2.8 | どの格子にも乗らない(8.333ms格子の残差1.74ms ≒ ランダム相当)。投入時刻をそのままトレース |

読み取れること:

- パネルは**固定120Hzではなく可変している**(vsync時の間隔が240Hz刻みの離散値を取る)。
  ただし55.46Hzに**ロックはしない** — 240/N Hz の離散ステップを混ぜて平均をソースレートに
  合わせる挙動で、瞬間間隔は σ5.3ms 揺れる。ProMotionは任意レート同期ではない。
- Immediate(= `displaySyncEnabled=false`, 本実装が使う経路)では present が
  **120Hzにゲートされない**。フレームはソースタイミングのまま出る。
  この経路でパネルが走査タイミングまで打ち直しているかは presentedTime からは分離できない
  (どちらの場合も投入時刻に一致する)。最終判断は目視 or ハイスピードカメラ。

再現手順とプローブ(Swift/Metal)は `tools/present_probe.swift` を参照。

#### 整数倍同期(実験、`--sync-multiple N`)と外部 FreeSync モニタ(2026-12-25, MacBook Pro M5 Pro + GDQ271UA 240Hz, macOS 27.2)

1フレームを N 本の帯に分け、帯が届くたびに vsync で1回だけ present する。
X68000 の 55.45Hz なら 4 倍 = 221.8Hz で、モニタの可変範囲(48〜240Hz)に入る。

- **モニタの OSD で Adaptive-Sync を入れておくこと。** 切れていると EDID が 48〜240Hz を
  申告していても macOS は非対応と判定し、可変のモードが一覧に出ない
- 可変のモードへは**実行中だけ**切り替える(`src/vrr.rs`)。終了すれば OS が元に戻す
- パネルの「出力・連携」→「可変リフレッシュに同期(実験)」でも入れられる(設定
  `fullscreen_vrr`)。このときの N は信号の垂直周波数とモニタの上限から自動で選び、
  モードが変わったら選び直す。可変にできないモニタでは、ふだんの描き方で出す
- **内蔵の ProMotion では同期しない**(パネルでも選べなくしてある)。「可変 24〜120Hz」と
  名乗るが、55.45Hz × 2 で出しても 120Hz の刻みのままで、間隔は 8.3ms が 92%、16.7ms が
  8%(σ2.3ms)。**回数の平均(111回/秒)だけでは見分けられないので、間隔の σ を見ること**
  (外部モニタの4倍同期は σ0.2〜0.5ms)
- **N × 垂直周波数がモニタの上限を超えないように選ぶ。** 61.5Hz の信号は 240Hz では 3 まで

プローブ(単色を present するだけ、55.45Hz × 4)で、可変と固定を6秒ずつ2回:

| 240Hz のモード | present→表示 中央値 | 表示間隔 σ |
|---|---|---|
| 可変 | 2.8 / 2.9 ms | 0.57 / 0.60 ms |
| 固定 | 7.3 / 9.8 ms | 1.14 / 1.13 ms |

**「60Hz で走査を始め、追いつかれないように present し続ける」方式は macOS では成立しなかった。**
48〜60Hz 可変のモード(1280×960 など)で1フレームに2回 present すると1〜2割が捨てられ、
4回以上は drawable が詰まってフレームレートごと落ちる。

★**測る・遊ぶときは、全画面の上に何も重ねないこと。** 通知やメニューバーが重なっている間、
macOS は直接表示をやめて合成に戻し、present→表示が 2〜3ms から 7〜8ms に延びて可変にも
追従しなくなる。全画面でメニューバーとウィンドウの枠が残ることがあったのは、
`with_borderless_game` で完全に隠して直した。通知は集中モードで止める。

帯が届いてから表示までは、起動中 stderr に「帯→画面」として毎秒出る(`RCX_PRESENT_CSV=パス`
なら `<パス>.band.csv` に1本ずつ)。
実機の X68000(768×512、55.45Hz、RGB555 約350Mbps)で、従来と交互に2回ずつ
(各 488 フレーム、取りこぼし 0):

| | 従来(8分割・Immediate・固定 240Hz) | 4倍同期(可変 240Hz) |
|---|---|---|
| 表示の回数 | 291〜296 回/秒 | **221.8 回/秒 = 55.45 × 4** |
| 帯→表示 平均 / σ | 3.8〜4.0 / 1.2 ms | 3.4〜3.6 / **0.4〜0.5 ms** |
| 帯→表示 99% | 7.1〜7.3 ms | 4.7〜5.5 ms |
| 画面上端の帯の表示周期 σ | 1.8 ms | **0.5 ms** |
| 走査1回(4.17ms)より短い間隔での切り替え | 9割 | なし |
| 行が届いてから表示まで(帯が溜まる待ち込みの平均) | **4.9〜5.1 ms** | 5.7〜5.8 ms |

上の表は presentedTime までの値で、走査の位置とパネルの遅れは含まない。

**画面の光で測った値**(同じ X68000・モニタ、OUTLAW で計測、各位置1回ずつ):

| 位置 | 従来 平均(最小〜最大) | 4倍同期 平均(最小〜最大) | 平均の差 |
|---|---|---|---|
| 上端 | **23.79** (20.96〜27.10) ms | 24.44 (24.26〜24.66) ms | +0.65 ms |
| 中央 | **16.75** (14.97〜18.65) ms | 19.99 (19.55〜23.89) ms | +3.24 ms |
| 下段 | **12.63** (10.33〜15.06) ms | 16.47 (16.24〜18.17) ms | +3.84 ms |

**平均の遅延は従来の方が小さい(3か所の平均で約2.6ms)。低遅延が目的なら従来のまま使う。**
4倍同期の得は、vsync で切り替えるので走査の途中で絵が変わらないことと、遅延がほぼ一定に
なること(上端の幅 6.1ms → 0.4ms)。差が下ほど大きいのは、帯が2倍の高さで溜まる待ちが
長いことと、毎回画面の上から走査し直すことで説明がつくが、切り分けはしていない。
位置どうしの差(上端ほど大きい)は OUTLAW の起点の取り方によるので、方式の比較にだけ使う。

**さらに縮めようとして、うまくいかなかったこと**(同じ機材):

- **走査中の絵への書き足しは macOS ではできない。** present した後に届いた行を、走査線が
  来る前に同じ drawable へ描き足そうとすると、macOS がその描画を完了させない。
  終わらないコマンドバッファが溜まり、2〜3秒で描画スレッドが止まる。drawable の
  IOSurface を別のテクスチャとして開いて描いても同じ
- **present の前に行を足しても縮まない。** 可変リフレッシュでは present がそのまま走査の
  始まりになるので、待ちの平均は区切りの位置によらず帯の高さの半分
- **従来方式の 16 分割は、8 分割との差を確認できなかった。** 中央の光で平均 16.54 ms
  (15.03〜18.25)、8 分割は 16.75 ms(14.97〜18.65)で、1回ずつの計測の誤差に入る。
  帯が溜まる待ちは 1.12 → 0.55 ms に減るが、行が届いてから表示までは 4.31 / 4.91 ms
  (8 分割は 4.87 / 4.84 ms)と回によって割れた。既定は 8 のまま
- 音声(AUDIO パケット, protocol-v0.md 参照)の再生は未実装。cpal クレートで
  リングバッファ再生を追加予定
- CONFIG パケット(音声ソース選択・ArgusX入力切替)のUIも未実装(プロトコル定義済み)
- インターレース: 現状の実装で自然に **weave 合成**になる(プロトコルの規約により
  LINE.line がフルフレーム行のため。検証済み)。**bob 表示**(フィールド縦2倍・
  フィールドレート表示、コーミングなし)は将来の表示オプション

#### Windows で元の周期に合わせて出す — 他の実装の事例と、目指す完成形(2026-12-19 調査、VRR モニタでは未実測)

Viewer が使えるのは **Windows のグラボを通した表示だけ**。その前提で、55Hz 前後の
機種を元の周期のまま映す方法を整理した。ここに書いた見込みは、断りがない限り
コードと既存の実測から推した話で、VRR モニタではまだ測っていない。

**他の実装の事例**(ほとんどがフォーラムの個人報告。公式の資料で裏付けたのは HDMI VRR の仕組みだけ)

- MAME / GroovyMAME + G-SYNC: R-Type が G-SYNC インジケータ点灯のまま 54〜55fps で滑らかに
  動いた([arcadecontrols](https://forum.arcadecontrols.com/index.php/topic,167176.0.html))、
  Raiden II が約57Hz で動いた([Blur Busters](https://forums.blurbusters.com/viewtopic.php?p=111357))。
  FreeSync の上限が 60Hz のモニタだと、59.63Hz や 60.606Hz の機種は範囲を外れて VRR が切れ、
  継ぎ目が出る。
- RetroArch: 1.7.4 から「Sync to Exact Content Framerate (G-Sync, FreeSync)」があり、コアが申告する
  周期(54.7Hz など)で出す([libretro](https://docs.libretro.com/guides/optimal-vsync))。
  vsync や swap interval の組み合わせ次第でフレームの間隔が乱れるという報告も多い。
- 参考(Viewer では取れない方法): MiSTer は `vsync_adjust=2` で **固定の非標準モード**
  (55Hz になる画素クロックとライン数のモード)を、`vrr_mode` で **HDMI VRR / FreeSync** を
  出せる。PC では CRU で作ったカスタム解像度を ROM ごとに切り替える
  [MegaRefresh](https://github.com/fzacchi/megarefresh) がある。

**固定の非標準モードと VRR の違い**

| | 固定の非標準モード | VRR(FreeSync / HDMI 2.1 VRR / Adaptive-Sync) |
|---|---|---|
| 事前の取り決め | なし。モニタが受けられるかは機種次第 | モニタが EDID で対応と範囲を申告し、グラボが合図のパケットを付けて送る |
| 周期の変え方 | モードそのもの(画素クロック・ライン数)を作り直す | 最大レートのモードのまま、垂直ブランキングのライン数だけを伸び縮みさせる(水平周波数は固定) |
| 周期を変えたとき | 暗転して同期を取り直す | 途切れない |
| フレームの長さ | 毎回同じ。ソースとずれると重複や欠けで帳尻を合わせる | present に合わせて毎回決まる。ずれは溜まらないが、present の揺れがそのまま出る |
| 1枚を走査する時間 | 周期いっぱい(55Hz なら約18ms。CRT と同じ) | 最大レートの速さ(144Hz なら約7ms)。残りはブランキング |
| 使える範囲 | モニタが受けられる周波数 | EDID の範囲だけ(下限 48Hz が多く、50Hz の機種は境界) |

**今の Viewer の位置**

- 低遅延全画面は DX12 + `Immediate`(DXGI の allow-tearing)で、PresentMon で全フレームが
  `Hardware: Independent Flip` だった。present の時刻はフレームの到着で決まる。
  G-SYNC / FreeSync が効く条件はそろっている。
- 描き方が既定の **8 分割だと、present は毎秒約440回**になり、VRR の上限を超える。
  パネルは最大レートに張り付き、VRR で 55Hz にはならない(下のパターン1の動き)。
  **「1フレームずつ」なら present は毎秒55回**で、パネルも 55Hz で走査する見込み(パターン2)。
- vsync(`Fifo`)は VRR の範囲内ならほぼ同じ結果になると見ている。VRR はパネルが present を
  待ってから走査を始めるので、範囲内なら待ちが生じない。差が出るのは範囲を外れたとき
  (上限超えで、オンなら待ち、オフなら継ぎ目)。60Hz 固定のモニタで vsync オンにすると、
  55Hz の絵が 60Hz の格子に乗って6フレームに1回同じ絵が2回出る(ジャダー)。
- ウィンドウ表示は DWM を通り、eframe の再描画に縛られる。macOS では 60Hz に量子化された。
  Windows は測っていないが、元の周期は期待しにくい。
- これまでの Windows の実測(Quadro P620 + 60Hz 液晶)は VRR の環境ではないので、
  パネルが追従するかは確かめられていない。

**目指す完成形のパターン**

遅延の数字は 55.46Hz のソースを 144Hz の VRR パネルに出す場合の目安。

| | 1. 高リフレッシュで書き換え続ける | 2. VRR で元の周期に合わせる | 3. VRR + 帯の差し替え |
|---|---|---|---|
| 設定 | 帯ごとに `Immediate`(今の既定、8 分割) | 1フレームずつ + VRR | 走査開始の時刻を選んで present し、以降は帯で差し替える |
| 遅延(上端) | 帯の待ち(約2.3ms)+ 次に走査が来るまで | 約1フレーム(18ms) | 約11ms(60Hz のモードなら約2ms) |
| 遅延(下端) | 同上 | 走査の時間(約7ms) | 帯の待ち(約2.3ms) |
| 時間の揺れ | パネルの周期に丸められる(144Hz で約7ms、240Hz で約4ms 刻み) | 無い(present の揺れを除く) | 無い(present の揺れを除く) |
| 要るもの | 高リフレッシュの液晶(VRR は不要) | VRR 対応で、範囲に周期が収まること | 2 に加えて、走査の開始を狙える精度 |
| 状態 | 実装済み | 実装済みの組み合わせで成り立つ見込み。未実測 | 理屈だけ。未試験 |

1. **高リフレッシュで書き換え続ける**(操作の反応を優先)
   届いた帯をすぐ出す。継ぎ目は走査線の近くに出るが、変わるのは新しく届いた行だけなので
   目立ちにくい。各行が画面に出る時刻はパネルの周期に丸められるので、なめらかな横スクロールでは
   わずかに揺れる。リフレッシュの速いパネルほど揺れは小さい。

2. **VRR で元の周期に合わせる**(なめらかさを優先)
   フレームが全部届いてから1回 present し、パネルの走査をソースの周期に合わせる。毎フレームが
   同じ長さで表示される。遅延は画面の位置で違い、上端はフレームが届き終わるのを待つぶん約1フレーム、
   下端は走査の時間だけ遅れる。追い込みどころ:
   - VRR モニタで実測する。`RCX_PRESENT_CSV` の present 間隔が 18.0ms で、モニタの OSD や
     ドライバのオーバーレイが 55Hz 前後を示せば追従している。8 分割と並べて、最大レートに
     張り付くことも確かめる。
   - **present をフレームの到着ではなくボードのタイムスタンプで決める。** 今は受信の揺れ
     (55.46Hz の実測でσ0.7ms)がそのまま走査の揺れになる。上の「タイムスタンプ駆動のジッタ
     平滑化」と同じ仕事。
   - VRR の範囲を外れる機種(60Hz を少し超える機種、50Hz の機種など)の扱いを決める。
   - 「VRR で出す」を選んだら描き方を1フレームずつにする、といった UI の整理。

3. **VRR + 帯の差し替え**(両立を狙う。beam racing)
   VRR ではパネルは present した時点で走査を始め、その走査はソースより速い。そこで、フレームの
   頭から「1フレームの時間 − 走査の時間」(約11ms)たったところで最初の present をして走査を
   始めさせ、あとは届いた帯を `Immediate` で差し替える。差し替えるのは走査線より下なので継ぎ目は
   見えず、走査が届く行を追い越すこともない。周期はソースどおりで揺れず、上端の遅延も約11ms で済む。
   下端は、走査が届いたばかりの行に追いつく形になるので、帯の待ちだけになる。
   - **1/8 届いたところで走査を始めると、追い越す。** 144Hz の走査は 1/8 画面を約0.9ms で進むが、
     データは 1/8 画面ぶん届くのに約2.3ms かかる。画面の約2割より下では走査がデータを追い越し、
     そこに前のフレームが映ったまま、次の走査まで残る(下の8割が1フレーム遅れ、境目も見える)。
     走査を始められるのは「残りが届き終わる時刻 ≒ 残りを走査し終える時刻」になったところ。
   - **追い越さずに早く始めるには、走査を遅くする。** VRR は今のモードの画素クロックと1ラインの
     長さを保ったまま垂直ブランキングだけを伸ばすので、走査の速さはモードの最大レートで決まる
     (はず)。Windows 側を 144Hz ではなく **60Hz のモード**にして VRR を使えば、走査は約16ms で
     ソースの18ms に近く、走査を始めるまでの待ちは約2ms になる。届いた帯を CRT とほぼ同じ速さで
     追いかける形で、遅延は「帯の待ち + present の遅れ」に近づく。60Hz を超える機種には、
     その周期をわずかに上回るモードが要る。
   - **モードの選び方は「ソースの周期をわずかに上回る、いちばん遅いモード」。** VRR はモードの
     最大レートより速く回れないので、ソースより遅いモード(55Hz のソースに 50Hz)では1枚の走査が
     次のフレームまでに終わらず、追従が崩れる。逆に速すぎるモードは、追い越さないよう走査の開始を
     遅らせるぶん遅延が増える。走査の時間は周期全体ではなく有効ラインのぶん(1080p60 で約16.2ms)
     なので、60Hz のモードでも 55Hz のソースには約2ms の待ちが残る。モニタが VRR 付きで出せる
     モードはふつう 60 / 75 / 100 / 120 / 144Hz の段階なので、目安は次のとおり:

     | ソース | 選ぶモード | 走査を始めるまでの待ち(目安) |
     |---|---|---|
     | 50〜59Hz の機種 | 60Hz | 約1〜4ms |
     | 60Hz をわずかに超える機種(60.6Hz など) | 75Hz | 約3ms |

     CRU などで 56Hz のようなカスタムモードを作れば待ちはさらに縮むが、利用者に OS 側の設定を
     残させることになるので採らない。
   - **モードは Viewer が自分で切り替える。** 低遅延全画面に入るときに `ChangeDisplaySettingsEx`
     で機種の周期に合うモード(60Hz か 75Hz)へ切り替え、抜けるときに戻す。設定が残らないので、
     利用者が覚えておくことは無い。切り替えでモニタが一度暗転するのは避けられない。
   - 表の遅延はどれも、present から画面に出るまでの遅れを含まない。
   難所は精度で、Windows では present からフリップまで中央値 5.3ms かかり、そのばらつきの中で
   走査の開始を狙えるかは分からない。ばらつきのぶん、走査を始める時刻に余裕を持たせる必要があり、
   その余裕がそのまま遅延に乗る。走査位置を読む手段(`D3DKMTGetScanLine` など)も要る。

**参考: 固定の非標準モードを Windows で使う場合**
Windows 側に 55.46Hz のカスタム解像度(CRU や GPU のコントロールパネル)を用意し、そこへ切り替えて
vsync で出す形になる。走査が周期いっぱいなので帯を追いかけて出す作りとは相性がいいが、
機種ごとにモードが要る、切り替えで暗転する、ソースとのずれが溜まる、利用者に OS 側の設定を
させる、と Viewer の完成形にするには不利が多い。参考にとどめる。
