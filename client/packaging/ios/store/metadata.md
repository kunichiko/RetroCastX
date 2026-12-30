# App Store の掲載文(iOS 版)

公開ページ: https://apps.apple.com/jp/app/retrocast-x/id6832254926 (1.5.1 を 2026-12-31 に公開)

App Store Connect に入れる文。新しい版を出す手順は [docs/mobile.md](../../../../docs/mobile.md) の 4.5。
画像は `make-screenshots.py` が `raw/` から作り、
`screenshots/` に置く。

## サブタイトル(30字まで)

あなたのスマホをレトロ機のディスプレイに

## プロモーション用テキスト(170字まで)

レトロPCやゲーム機の映像を、専用ボード「RetroCast X」から LAN 経由で受けて iPhone・iPad に映します。ボードが無くても、アプリ内のデモで画面と操作を試せます。

## 概要(4000字まで)

RetroCast X は、最近のディスプレイでは直接表示できないレトロPC、アーケード基板、家庭用ゲーム機の映像を、iPhone・iPad に表示するアプリです。

※ 映像を見るには、専用のハードウェア「RetroCast X ボード」が別途必要です。ボードが無くても、アプリ内の「デモ」で画面と操作を試せます。

■ しくみ
・ハードウェア: 映像と音声をデジタル化し、なるべく生の状態のまま Gigabit Ethernet (1000BASE-T) で LAN に送ります
・このアプリ: 送られてきた信号を端末側で処理し、画面に再現します

■ 主な機能
・同じネットワークのボードを自動で見つけて接続(IP アドレスの入力も可能)
・4つの入力端子(ビデオ / RGB 21ピン / RGB 15ピン / デジタルRGB)と、機種の選択
・「スキャン」でドットクロックと位相を自動調整
・縦横比、回転、拡大のしかた、インターレース解除、モニタ風の枠などの表示設定
・コンポジット / S端子のカラー表示
・ボードから届く音声の再生
・自分用の機種設定の作成と保存

■ デモ
ボード一覧の「デモ」を押すと、端末の中で作ったテスト映像と音が流れます。入力を切り替えて、機種ごとの映り方や設定を試せます。

■ ご注意
・アプリの表示は日本語のみです
・初回に「ローカルネットワーク」の許可を求めます。ボードを見つけて映像を受け取るために使います
・ネットワークの速度や端末の性能によっては、映像が欠けたり遅れたりすることがあります。Wi-Fi より有線 LAN(USB の Ethernet アダプタ)をおすすめします
・アカウント登録は不要です。データの収集は行いません

ハードウェアとソフトウェアはオープンソースです。
https://github.com/kunichiko/RetroCastX

## キーワード(100字まで)

機種名(他社の商標)は入れない(審査ガイドライン 2.3.7)。

レトロPC,レトロゲーム,RGB,アナログRGB,キャプチャ,ブラウン管,CRT,15kHz,24kHz,31kHz,S端子,コンポジット,ビューア,アーケード基板,低解像度,ドット絵

## URL・著作権など

| 項目 | 値 |
|---|---|
| サポート URL / マーケティング URL | https://kunichiko.ohnaka.jp/products/retrocastx |
| プライバシーポリシー | https://kunichiko.github.io/RetroCastX/privacy/ |
| 著作権 | 2026 Kunihiko Ohnaka |
| カテゴリ | ユーティリティ / エンターテインメント |
| App のプライバシー | データの収集なし |
| サインイン | 不要 |

## 審査メモ(4000字まで)

最後の動画は、専用ハードウェアが要るアプリに Apple が求めているもの。次の版の審査でも
使うので、消したり非公開にしたりしない。限定公開なので、URL はここに書かず、
App Store Connect の審査メモから写す。

Thank you for reviewing RetroCast X.

ABOUT THE APP
RetroCast X is the companion viewer for the RetroCast X board, a dedicated hardware device that digitizes the video and audio output of vintage computers and game consoles and streams it over the local network (UDP). This app receives the stream, processes it on the device and displays it.

NO HARDWARE IS NEEDED FOR REVIEW: BUILT-IN DEMO
The app includes a demo that generates the same kind of signal as a real board, entirely on the device. It uses the same receiving, decoding and display code as a real board.

Steps (the user interface is in Japanese; English meanings are in brackets):
1. Launch the app. iOS may ask for Local Network permission. The demo does not need it.
2. On the board list, tap the item "デモ" [Demo]. It has a dashed border.
3. Test video (color bars, gradients and a moving box) and music start playing. If the control panel is covering the video, tap "映像に戻る" [Back to video] at the top right.
4. Tap the video, or "設定" [Settings] at the top right, to open the control panel.
5. Under "入力" [Input], tap one of the inputs to switch the simulated machine: 入力1 composite video, 入力2 21-pin RGB, 入力3 15-pin RGB. The picture and resolution change accordingly.
6. Open "映像" [Video] or "音声" [Audio] in the lower part of the panel to try the display and sound settings. "ミュート" [Mute] turns the sound off.
7. Tap "映像に戻る" [Back to video] to close the panel, then "‹ 切断" [Disconnect] at the top left to return to the board list.

LOCAL NETWORK PERMISSION
It is used only to find RetroCast X boards on the same network and to receive video and audio from them. The permission text in Japanese means: "Used to find RetroCastX boards on the same network and to receive video and audio." The app uses the Multicast Networking entitlement, granted by Apple, for the UDP broadcast that finds the boards.

OTHER
- No account, sign-in, purchases, ads, analytics or tracking.
- The video shown is the output of hardware owned and connected by the user. The app provides no games or other third-party content.

DEMO VIDEO WITH THE REAL HARDWARE
<動画の URL> (unlisted)
Filmed with a separate camera, not a screen recording. It shows the app on a physical iPhone finding and connecting to a RetroCast X board, displaying the live output of a vintage computer (Sharp X68000), and switching inputs.
