# RetroCastX

基板(`hardware/`)・Viewer(`client/` `host/`)・ゲートウェア(`gateware/`)が
同居するリポジトリ。

## ブランチ運用

長く生きるブランチは `main` だけ。`develop` や `develop-pcb` のような
領域別の長寿命ブランチは作らない。

- 作業は `main` から `pcb/…` `viewer/…` `gw/…` `docs/…` の短命ブランチを切り、
  `main` に戻したら消す。
- リリースはタグで区別する: Viewer `vX.Y.Z`、ゲートウェア `gw-vX.Y.Z`、
  基板 `vX.Y.Z-pcb`。

- 版上げ(リリース用)の PR を作るときは、次の2つも同じ PR に入れる。
  - 前回のタグからの変更を見て、追加した機能がユーザーマニュアル
    (`docs/manual/index.html`)に書かれているか確認し、無ければ足す。
    確認の結果は PR の説明に書く。
  - マニュアルの表紙の版と「最終更新」の日付を直す。

詳細は [CONTRIBUTING.md](CONTRIBUTING.md) の「ブランチとリリースの運用」。

## コミット

- すべてのコミットに `Signed-off-by` を付ける(DCO の CI がある)。
  `.githooks/prepare-commit-msg` が自動で付けるので、`git config --get core.hooksPath`
  が `.githooks` でなければ、まず `git config core.hooksPath .githooks` を実行する。
- コミットメッセージは日本語で、既存の履歴の書き方に合わせる。
