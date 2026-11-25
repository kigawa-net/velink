# velink

Web ページ、既存ブラウザ、ネイティブアプリケーション、開発環境を単一の UI に統合する
プラットフォームです。要件は [docs/requirements-v2.1.md](docs/requirements-v2.1.md) を参照してください。

現在実装されているのは次の 2 つです。

- **Velink Shell** — Phase 1 のブラウザシェル（タブ、Workspace、Split View、Command Palette）
- **Remote Desktop** — Kubernetes 上の VNC サーバーへのリモートアクセス

## Velink Shell

```sh
cargo run -p velink-shell
```

常設のツールバーを持たず、必要なときだけ UI を出します。

| 操作 | ショートカット |
| --- | --- |
| Command Palette | `Ctrl+K` |
| URL を開く | `Ctrl+L` |
| 新しいタブ | `Ctrl+T` |
| タブを閉じる | `Ctrl+W` |
| 次 / 前のタブ | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| タブを指定 | `Ctrl+1`〜`Ctrl+9` |
| 右 / 下に分割 | `Ctrl+D` / `Ctrl+Shift+D` |
| 新しい Workspace | `Ctrl+Shift+N` |
| セキュリティ情報 | `Ctrl+Shift+S` |
| 終了 | `Ctrl+Q` |

タブバーは画面上端にポインタを移動するか、`Ctrl` を押している間だけ表示されます。
ネイティブセキュリティオーバーレイは右下に常時表示されます。

この段階ではページ内容は描画されません。URL はタブに保持され、Web Engine（Phase 05）と
外部ブラウザの埋め込み（Phase 02）は未接続であることを画面に明示します。

## Remote Desktop

Kubernetes 上の VNC サーバー（Xvfb + XFCE + TigerVNC）を WebSocket 経由で操作します。
RFB 3.8 に対応し、1 Pod = 1 クライアント同時接続です。

```sh
cargo run -p velink-desktop -- remote ws://接続先:8080/vnc
```

詳細は [remote-access.md](docs/remote-access.md) を参照。

## プロジェクト構成

| パッケージ | 説明 |
| --- | --- |
| velink-core | タブ・Workspace・分割レイアウトの共有モデル、リモートセッション |
| velink-shell | Phase 1 のブラウザシェル（egui） |
| velink-remote | VNC サーバー、WebSocket ブリッジ、Dockerfile |
| velink-desktop | VNC クライアント（minifb 描画） |
| wayland-compositor | Wayland コンポジター（Smithay、SHM キャプチャ） |
