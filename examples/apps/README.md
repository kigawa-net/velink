# コンテナ化デスクトップアプリの詰め合わせ

velink の **Desktop app (VNC)** の実例を7アプリ分まとめたワークスペースです。
各アプリは公式クライアントをコンテナ内で動かし、Xvfb + x11vnc で VNC 化
したイメージを velink-desktop の Apps タブから **Start & Connect** で開きます。

| アプリ | イメージ | VNC ポート | 備考 |
|---|---|---|---|
| Discord | `velink-discord` | 5900 | 初回起動時に本体を $HOME へ展開 |
| Telegram | `velink-telegram` | 5901 | 公式 tar.xz（Qt 同梱） |
| VS Code | `velink-vscode` | 5902 | 拡張機能・設定は $HOME に永続 |
| Slack | `velink-slack` | 5903 | |
| LibreOffice | `velink-libreoffice` | 5904 | 日本語 UI・CJK フォント同梱 |
| Obsidian | `velink-obsidian` | 5905 | vault は $HOME 配下に作成 |
| Xfce デスクトップ | `velink-xfce` | 5906 | 完全なデスクトップ（下記参照） |

イメージはすべて `harbor.kigawa.net/library/` の**公開**プロジェクトにあり、
ログインなしで pull できます。各イメージは digest 固定済みのマニフェストで
登録されているので、**Lock** を押せばそのまま起動できます。

## 使い方

1. Docker（または Podman）が起動していること
2. `velink-desktop containers <このディレクトリ>` で Apps タブを開く
3. **Lock**（digest 済みなので追加解決は起きない）
4. 一覧からアプリを選び **Start & Connect**
   - 初回はイメージの pull（数十〜数百 MB）とアプリの初回セットアップで
     10〜60 秒かかることがあります

複数のアプリを同時に起動できます（アプリごとにポートが違います）。
ログイン状態・設定・ドキュメントは各アプリの `data/<名前>/home` に保存され、
Stop → Start しても残ります。

## ほかの PC で使う

1. GitHub Releases（`kigawa-net/velink`）から最新の velink-desktop を入れる
   （macOS: `.dmg`、Windows: `-setup.exe`）
2. このリポジトリを clone するか `examples/apps/` をコピーする
3. Docker（または Podman）を起動し、そのディレクトリを指定して開く

   ```sh
   velink-desktop containers <clone先>/examples/apps
   ```

イメージは `harbor.kigawa.net` の公開プロジェクトにあるため、
`harbor.kigawa.net` に到達できるネットワーク（VPN など）が必要です。

## ポートが衝突したら

`url: vnc://127.0.0.1:<ポート>` を変え、対応するイメージの `VNC_PORT`
環境変数（各イメージの Dockerfile で `ENV VNC_PORT`）と一致させてください。
velink は URL のポートをそのままホストとコンテナの両方に割り当てます。

## Xfce デスクトップについて

`velink-xfce` は完全なデスクトップです。ただし:

- **apt での追加インストールはできません**（velink はコンテナを非 root・
  `--cap-drop=ALL`・`no-new-privileges` で動かすため）。パッケージを足すには
  `images/xfce/Dockerfile` を拡張してイメージを再ビルドします。
- **$HOME に入れるものは自由**: AppImage や tar 配布のツールを
  `data/xfce/home` 配下に置けば永続化され、追加ビルドなしで使えます
  （同梱: git, nano, curl, wget, unzip）。

## イメージの作り直し

```sh
# base が先（すべてのアプリの土台: Xvfb + x11vnc + CJK フォント + nss）
docker build -t harbor.kigawa.net/library/velink-desktop-base:latest images/base
docker build -t velink-discord:dev images/discord        # ほか同様
docker tag velink-discord:dev harbor.kigawa.net/library/velink-discord:latest
docker push harbor.kigawa.net/library/velink-discord:latest

# digest を確認して applications/*.yaml に反映してから velink lock
docker buildx imagetools inspect harbor.kigawa.net/library/velink-discord:latest
```

## 制約（すべてのコンテナアプリ共通）

- **マイクは未対応** → Discord/Slack の音声通話は使えません（テキストは OK）
- **GPU なし**（CPU 描画）→ 3D ゲーム・動画編集は非現実的
- イメージは **amd64 のみ** → Apple Silicon の Mac は Docker Desktop の
  エミュレーションで動作（チャット類は問題なし）
- コピー＆ペーストはビルトイン viewer では未同期（Remmina 等の外部
  viewer なら同期可）
