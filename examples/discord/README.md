# Discord をコンテナ化して VNC で開く例

velink の **Desktop app (VNC)** の実例です。Discord 公式クライアントをコンテナ
内で動かし、Xvfb + x11vnc で VNC 化したイメージを、velink-desktop の Apps
タブから **Start & Connect** で開きます。ホストに Discord を入れる必要は
ありません（Docker / Podman だけあれば動きます）。

## 使い方

1. イメージは Harbor から匿名で pull できます:
   `harbor.kigawa.net/library/velink-discord`
2. `velink-desktop containers <このディレクトリ>` で Apps タブを開く
   （CLI なら `velink status`）
3. **Lock** を押す。この例は digest を pin 済みなので追加の解決は起きない
4. **Start & Connect**（CLI なら `velink run discord` → Connect）で
   ログイン画面が VNC ビューアに開く

ログイン状態と設定は `data/discord/home`（コンテナの `/home/velink`）に
永続化されるので、Stop → Start しても残ります。

## マニフェストのポイント

- `display.mode: vnc` + `url: vnc://127.0.0.1:5900` — 一覧で
  **Desktop app (VNC)** と分類され Connect が出る。起動時に 5900 を
  **ループバックだけ** で公開する（LAN に出ない）。
- `permissions.network: bridge` — デスクトップアプリの既定。
  `--network=host` は Docker Desktop でポート公開が無視され、さらに VNC が
  LAN に露出するので使いません。
- `runtime.readOnlyRootFilesystem: true` — ルートは読み取り専用。
  Discord は `$HOME` と `/tmp` だけに書くのでこの設定で動きます
  （`/tmp` には velink が tmpfs を当てます）。
- `image.digest` — 実行するイメージの固定。**Lock** は未固定のコンテナ
  アプリの digest を自動で解決してこの欄に書き込みます（ローカルに無ければ
  pull してから解決）。解決できない場合は警告を出して lock は続行します。

## イメージの作り直し

```sh
# base（Xvfb + x11vnc + CJK フォントの土台）が先。未ビルドなら:
docker build -t harbor.kigawa.net/library/velink-desktop-base:latest images/base
docker build -t velink-discord:dev images/discord
docker tag velink-discord:dev harbor.kigawa.net/library/velink-discord:latest
docker push harbor.kigawa.net/library/velink-discord:latest

# digest を確認して applications/discord.yaml に反映
docker buildx imagetools inspect harbor.kigawa.net/library/velink-discord:latest
```

ローカルだけで使う場合は `velink lock` が digest を解決します（push 済みの
イメージのみ。ローカルに build しただけのイメージは daemon が manifest
digest を持たないため pin できないので、レジストリに push してください）。

## GUI から登録する場合

Apps タブの登録フォームで:

- Kind: **Desktop**
- Image: `harbor.kigawa.net/library/velink-discord:latest`
- Port: `5900`

登録後に **Lock** を押すと digest が自動で pin され、そのまま
**Start & Connect** で開けます。登録時のマニフェストは
`readOnlyRootFilesystem: false` で作られるので、 hardened にしたい場合は
`applications/<名前>.yaml` を手で直してから再度 **Lock** してください。
