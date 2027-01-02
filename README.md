# velink

Web ページ、既存ブラウザ、ネイティブアプリケーション、開発環境を単一の UI に統合し、
宣言的な定義から再現可能なコンピューティング環境を構築するプラットフォームです。
要件は [docs/requirements-v3.md](docs/requirements-v3.md) を参照してください（v2.1 は v3 に置き換えられました）。

現在実装されているのは次の 2 つです。

- **Velink Shell** — 統合ブラウザシェル（タブ、Workspace、Split View、Command Palette、仮想 Wayland）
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
| 閉じたタブを復元 | `Ctrl+Shift+T` |
| 次 / 前のタブ | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| タブを左右へ移動 | `Ctrl+Shift+Left` / `Ctrl+Shift+Right` |
| タブを指定 | `Ctrl+1`〜`Ctrl+9` |
| 右 / 下に分割 | `Ctrl+D` / `Ctrl+Shift+D` |
| 新しい Workspace | `Ctrl+Shift+N` |
| Workspace 名を変更 | `Ctrl+Shift+R` |
| セキュリティ情報 | `Ctrl+Shift+S` |
| 設定 | `Ctrl+,` |
| フルスクリーン | `F11` |
| Detach（ウィンドウを残して終了） | `Ctrl+Shift+Q` |
| フォーカス中のアプリを一時停止 / 再開 | `Ctrl+Alt+S` / `Ctrl+Alt+R` |
| 終了 | `Ctrl+Q` |

タブはドラッグ＆ドロップでも並べ替えできます。Command Palette の
**Move Tab to Workspace: 名前** でフォーカス中のタブを別の Workspace へ
移動できます（WS-09）。タブの内容・ウィンドウ・起動状態はそのまま残ります。

タブバーは画面上端にポインタを移動するか、`Ctrl` を押している間だけ表示されます。
ネイティブセキュリティオーバーレイは右下に常時表示されます。
非表示タブのブラウザフレーム取得は停止し、表示に戻ったときに再開します。

Detach を選ぶと Shell だけが終了し、compositor とウィンドウはそのまま残ります。
次に Shell を起動すると同じウィンドウへ再参加します（SS-03）。Socket の所在は
`~/.config/velink/compositor.json` に記録され、compositor が死んでいる場合は
この記録は捨てて新しい compositor を起動します。Ctrl+Q の終了は compositor と
アプリも一緒に停止します。

**Suspend Focused App** / **Resume Focused App**（`Ctrl+Alt+S` / `Ctrl+Alt+R`）は、
フォーカス中のタブのプロセスを一時停止・再開します（SS-04 / SS-05）。ウィンドウは
最後のフレームを保ったまま、ホストプロセスは SIGSTOP でその子孫ごと、コンテナは
`docker`/`podman pause` で凍結されます。ローカルのターミナルタブは Shell 自身が
PTY を所有しているため、こちらも同じくプロセスタリーごと停止します。
停止中は描画も入力も止まり、**Resume** で元通りになります。
停止中のタブはタイトルに `[paused]` と表示されます（保存されるタイトル・履歴・
セッションファイルは変わりません）。

Workspace、タブ、分割レイアウト、フォーカスは `~/.config/velink/session.json`（`XDG_CONFIG_HOME` を尊重）に
保存され、次回起動時に復元されます。外部ブラウザのプロセスは復元せず、タブは「closed」として表示します。
閉じたブラウザタブは **Reopen in Firefox / Chromium** から同じタブで開き直せます。

Workspace ごとに既定ブラウザを設定できます。Command Palette の
**Workspace Browser: Firefox / Chromium / Automatic** で選択し、
**Open Workspace Browser** でそのブラウザを開きます。

Command Palette の **Open Private in Firefox / Chromium** でプライベートウィンドウを
開きます。タブの URL は `about:blank` として扱い、閲覧履歴には記録しません。

Command Palette の **Open Kiosk in Firefox / Chromium** でクロームレス全画面
（`--kiosk`）のウィンドウを開きます（EB-11）。フォーカス中の URL を表示し、
履歴には記録しません。閉じた後は通常タブとして開き直せます。

Command Palette の **Open Host App** から、ホストの Wayland GUI アプリを
プログラム名と引数で起動できます（例: `weston-terminal --font-size=12`）。
引用符とバックスラッシュに対応します。コンテナ隔離はないため信頼済みアプリ専用です。
起動コマンドはセッションに保存され、再起動後は閉じたタブとして復元されます。
**Relaunch** から同じコマンドで再実行できます。

Workspace は環境定義（`workspace.yaml` を含むディレクトリ）と関連付けられます。
Command Palette の **Associate Environment** でパスを指定すると検証して保存し、
**Clear Environment Association** で解除します。関連付けは Workspace ごとに
セッションへ保存され、セキュリティ情報にも表示されます。
関連付けた環境のアプリは **Environment App: 名前** から起動できます。host GUI /
ブラウザ / コンテナの違いは Manifest に従って振り分けます。GUI を持たない
`local-container` アプリ（`command` だけの CLI）は、同じマウント・環境変数・
ネットワーク制限のまま `docker`/`podman run -it` のターミナルタブとして開きます。
起動したタブは環境とアプリ名を保持し、ウィンドウが閉じた後も **Relaunch** で
同じ定義から再起動できます。
`placement: remote` のアプリは exkes のランタイムへ端末タブで接続します
（`velink deploy` で RUNNING にしておく。画面転送は未実装）。

開いた URL は `~/.config/velink/history.json` に記録され、Command Palette の
**History: …** から再利用できます（外部ブラウザ内部の履歴は取得しません）。

`Ctrl+Shift+B` で現在のタブをブックマークできます（`~/.config/velink/bookmarks.json`）。
ブックマークは Command Palette の **Bookmark: …** から開けます。

`Ctrl+,` で設定を開き、Firefox / Chromium の実行ファイルパス、
ダーク／ライトテーマ、検索エンジン、ショートカットを指定できます
（`~/.config/velink/settings.json`）。ブラウザパスの変更はランタイムの
次回起動時に反映されます。

ショートカットは設定ダイアログの一覧で再割り当てできます（例 `Ctrl+Shift+N`）。
空白＝既定値、解析できない入力は保存時に既定へ戻します。設定ファイルは
`"shortcuts": {"tab.new": "Ctrl+J"}` の形でオーバーライドを持ち、
未対応のアクションや壊れた値は無視されます。

操作の監査ログを `~/.local/state/velink/audit.jsonl`（`XDG_STATE_HOME` を尊重）に JSONL で追記します。
ブラウザ起動、URL 移動、タブ終了、設定変更、クリップボード設定（サイズのみ）などを記録し、
5 MB を超えるとローテーションします。

この段階では内部タブのページ内容は描画されません。URL はタブに保持され、Web Engine（Phase 05）は
未接続であることを画面に明示します。外部ブラウザのタブは下記の Phase 2 経路で映像を表示します。

## 外部ブラウザの埋め込み（Phase 2 / 途中）

Shell は `velink-compositor` を子プロセスとして起動し、仮想 Wayland 上で Firefox / Chromium を
実行して、そのウィンドウをタブとして表示します。

```sh
cargo build -p wayland-compositor
cargo run -p velink-shell
```

`Ctrl+K` から **Open in Firefox** または **Open in Chromium** を選ぶと、起動要求が
コンポジターに送られ、最初に生成されたトップレベルウィンドウが新しいタブに結び付きます。
`velink-compositor` が Shell の隣にない場合は `VELINK_COMPOSITOR=/path/to/velink-compositor`
を設定してください。

現時点の制限:

- トップレベル・Popup・Subsurface の SHM バッファを取得し、子サーフェスは親の上に重ねて表示
- Popup / Subsurface へのポインタ入力を子サーフェスへ振り分ける
- キーボード・マウス・ホイールは転送するが、IME・タッチ・ペンは未対応
- ブラウザが設定した名前付きカーソル（Text / Pointer / Resize など）を Velink 側に反映する
- `wl_data_device_manager` を提供。ホストとブラウザ間のテキストのコピー＆ペーストに対応
  （プレーンテキストのみ）
- キーボードは evdev キーコードを送るため、配列はコンポジター側の XKB 設定（既定 US）に従う
- 外部ブラウザタブで `Ctrl+L` から URL を入力すると、ブラウザのアドレスバーへ
  `Ctrl+L` → 文字入力 → Enter を合成して移動する（US 配列で入力できる ASCII のみ）
- 空白を含む入力は設定した検索エンジン（DuckDuckGo / Google / Bing）の検索 URL に変換する。
  日本語などのクエリも percent-encode されるため、外部ブラウザへ入力できる
- ブラウザが追加で開いたトップレベルウィンドウは自動的に別タブになる
- ウィンドウのリサイズはペインサイズに追従
- Ubuntu の snap 版 Firefox / Chromium は起動時に検出してエラーを表示する。
  deb 版・公式ビルドを使うか、設定（または `VELINK_FIREFOX_BIN` / `VELINK_CHROMIUM_BIN`）でパスを指定する
- ブラウザが 30 秒以内にウィンドウを作らない場合はタブを closed にし、診断を促す
- Chromium は SHM 経路を使うため `--disable-gpu` で起動する
- ブラウザの標準エラーを確認するには `VELINK_BROWSER_LOG=1` を設定する

### ホストの GUI アプリ

```sh
velink launch weston-terminal
velink launch --application demo gtk4-demo
```

稼働中の compositor の仮想 Wayland Display 上でホストの GUI プログラムを起動し、
最初のウィンドウをタブとして表示します。コンテナ隔離はなく、信頼済みアプリ専用です。
XWayland は無いため Wayland 対応アプリに限ります。詳細は
[CLI マニュアル](docs/cli.md#13-ホストguiアプリの起動) を参照してください。

## Remote Desktop

Kubernetes 上の VNC サーバー（Xvfb + XFCE + TigerVNC）を WebSocket 経由で操作します。
RFB 3.8 に対応し、1 Pod = 1 クライアント同時接続です。

```sh
cargo run -p velink-desktop -- remote ws://接続先:8080/vnc
```

詳細は [remote-access.md](docs/remote-access.md) を参照。

## コンテナ化デスクトップアプリ（VNC）

Docker / Podman 上で公式クライアントを Xvfb + x11vnc 付きで動かし、
velink-desktop の Apps タブから VNC で操作する例を `examples/apps/` に
7 アプリ分（Discord, Telegram, VS Code, Slack, LibreOffice, Obsidian, Xfce）
用意しています。

```sh
velink-desktop containers examples/apps
```

イメージの構成やほかの PC での使い方は
[examples/apps/README.md](examples/apps/README.md) を参照してください。

## プロジェクト構成

| パッケージ | 説明 |
| --- | --- |
| velink-core | タブ・Workspace・分割レイアウトの共有モデル、リモートセッション |
| velink-ipc | Shell とコンポジター間の Unix socket プロトコル |
| velink-runtime | 実行バックエンド（Local Native / Rootless Podman）と共通インターフェース |
| velink-env | 環境定義（Application / Workspace Manifest、Lockfile、Digest 検証、スナップショット） |
| velink-cli | `velink` CLI（init / lock / apply / diff / verify / run / stop / status / repair / recreate / launch / cp / snapshot / rollback / export / import）。使い方は [CLI マニュアル](docs/cli.md) |
| velink-shell | Phase 1/2 のブラウザシェル（egui）。`VELINK_COMPOSITOR_SOCKET` が指す
稼働中のコンポジターがあればそこに接続し（再起動後の再合流）、なければ専用に起動する |
| velink-remote | VNC サーバー、WebSocket ブリッジ、Dockerfile |
| velink-desktop | VNC クライアント（minifb 描画） |
| wayland-compositor | 仮想 Wayland コンポジター（Smithay、ウィンドウ単位の SHM キャプチャ、`velink-compositor` デーモン） |
