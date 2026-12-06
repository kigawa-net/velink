# Kubernetes リモートデスクトップ

Kubernetes 1.25+、Rust 1.85+ を対象にした単一セッションの開発用リモートデスクトップ。
Pod 内で Xvfb → XFCE → TigerVNC scraping server を起動し、RFB 3.8 を
WebSocket のバイナリメッセージで転送する。クライアントは ZRLE・Hextile・Raw のうち
サーバーが選んだエンコーディングで画面を受信し、32-bit RGB を専用ウィンドウに
表示する。キー・ポインター・スクロールを送信する。
既存の `firefox <url>` / `chromium <url>` コマンドは従来どおり利用できる。

## ビルドと配置

```sh
cargo build --workspace
cargo test --workspace
# リポジトリルートで実行
docker build -f crates/velink-remote/Dockerfile -t velink-remote:dev .
# 使用クラスタにイメージをロードするか、レジストリへ push して Deployment の image を変更する。
# kind の場合:
kind load docker-image velink-remote:dev
kubectl apply -f deploy/kubernetes/
kubectl rollout status deployment/velink-remote
kubectl port-forward service/velink-remote 8080:8080
```

別ターミナルのローカル PC で接続する:

```sh
cargo run -p velink-desktop -- remote ws://127.0.0.1:8080/vnc
```

### ローカル実行（Kubernetes 不要）

サーバーバイナリは Kubernetes に依存しない。ServiceAccount トークンが無い環境では
Lease 確保をスキップし、そのまま Xvfb + XFCE + TigerVNC を起動する。
Docker さえあればクラスタなしで使える（Apple Silicon の Mac の Docker Desktop でも可。
ホストのアーキテクチャ向けにビルドされる）:

```sh
# リポジトリルートで実行。初回は Rust のコンパイルで数分〜十数分かかる
docker build -f crates/velink-remote/Dockerfile -t velink-remote:local .
docker run --rm -p 8080:8080 velink-remote:local
```

別のターミナルから `ws://127.0.0.1:8080/vnc` に接続する。
`ws://` は平文・認証なしのため信頼できるローカル経路専用。
解像度は環境変数で変えられる（例: `-e VELINK_WIDTH=1600 -e VELINK_HEIGHT=900`）。

Linux のクライアントは X11 または XWayland が必要。
ビルド時には X11 開発パッケージ（Debian/Ubuntu: `libx11-dev`）を用意する。
Windows でも同じコマンドを使用できる。

表示された XFCE デスクトップでターミナルを開き、文字入力、クリック、スクロールを
確認する。ウィンドウを閉じると接続を終了する。Pod のデスクトップは存続するので
同じ URL に再接続できる。同時に別クライアントが接続すると HTTP 409 を返す。
接続失敗は標準エラーに表示する。キー/ボタンはフォーカスを失った際に解放する。

## 設定

| 環境変数 | 既定値 | 内容 |
| --- | --- | --- |
| `VELINK_LISTEN` | `0.0.0.0:8080` | WebSocket / health HTTP 待受 |
| `VELINK_DISPLAY` | `99` | Xvfb の display 番号 |
| `VELINK_WIDTH` / `VELINK_HEIGHT` | `1280` / `720` | 固定解像度（最大 16 megapixels） |
| `VELINK_VNC_PORT` | `5900` | Pod 内の loopback VNC ポート |
| `VELINK_DESKTOP_COMMAND` | `startxfce4` | dbus-run-session で起動するデスクトップコマンド |
| `VELINK_ALLOWED_USERS` | 未設定（全許可） | `X-Forwarded-User` が一致するユーザーだけに `/vnc` を許可する。カンマ区切り、大文字小文字は無視 |
| `POD_NAMESPACE` / `POD_NAME` | `default` / 未指定 | Downward API 由来のログ用 Pod 情報 |

`/healthz` はデスクトップ起動後に応答する。子プロセスが終了するとサーバーも終了し、
Kubernetes が Pod のコンテナを再起動する。SIGTERM / Ctrl+C で所有する子プロセスを終了する。
クラスタ API 操作や RBAC は不要。Pod の作成はマニフェストで行う。

## 範囲と制約

- サーバー自体に認証・TLS はない。TLS 終端と認証は前段（Ingress + oauth2-proxy）が担う。
  クラスタ内の Service は ClusterIP のままとし、開発時は `kubectl port-forward` 経由で接続できる。
- TigerVNC は `127.0.0.1` のみで待受。WebSocket 接続は一度に 1 つ。
- 解像度は起動時固定。複数セッション、画面サイズ自動変更は未対応。
- キーボードは US 配列。IME/preedit、クリップボード同期、音声転送は未対応。
- 画面は ZRLE・Hextile・Raw に対応し、TigerVNC は通常 ZRLE を選ぶ。ZRLE は
  zlib 圧縮のため、Raw のみだった頃より帯域と遅延が大きく減る。それでも
  足りない場合は解像度を下げる。動的な解像度変更は未対応。
- Pod 再作成時にデスクトップ状態は失われる。

プロトコル仕様: [RFB 3.8 (RFC 6143)](https://www.rfc-editor.org/rfc/rfc6143.html)、
サーバーオプション: [TigerVNC x0vncserver](https://tigervnc.org/doc/x0vncserver.html)。

## 標準 VNC サーバーへの直接接続（サーバー不要）

デスクトップ版単体で、一般的な VNC サーバーに直接接続できる。
`velink-remote`（Docker / Kubernetes）は不要:

```sh
velink-desktop remote vnc://host[:port]
```

ポート省略時は 5900。WebSocket ではなく生の TCP で RFB 3.8 を話す。
対応する認証は SecurityTypes=None（認証なし）と VNC パスワード認証のみ。
VNC パスワードが必要なサーバーには `VELINK_VNC_PASSWORD` 環境変数か、
設定ファイルのパスワード キーで渡す（平文保存のため権限 0600 のこと）。
パスワードは **ホストごと** に保存されるので、パスワードの違うサーバーを
切り替えても互いに上書きしません（`Connect` 時に保存、接続パネルの
**Forget** で削除）。優先順位は環境変数 → `vnc_password.<host>[:port]` →
共有の `vnc_password`（従来のキー。引き続き有効）です:

```sh
VELINK_VNC_PASSWORD=secret velink-desktop remote vnc://host:5900
```

```toml
endpoint = "vnc://host:5900"
vnc_password.host:5900 = "secret" # このホスト専用
vnc_password = "secret"            # 共有（後方互換）
```

例:

- `x11vnc -nopw -display :0`（Linux デスクトップの共有）
- `vncserver -SecurityTypes None`（TigerVNC）
- QEMU の `-vnc`（既定の認証なし）
- macOS の画面共有（VNC 使用者用のパスワードを設定した場合）

macOS の画面共有のように VNC パスワードもユーザー認証も無いサーバーには接続できない。
パスワードが違う・未設定のまま要求された場合はエラーメッセージで案内する。

## 外部ブラウザの起動（サーバー不要）

`velink-desktop firefox <url>` / `velink-desktop chromium <url>` はホストの
ブラウザを子プロセスとして起動して待つだけなので、サーバーなしで使える。
macOS では `/Applications` と `~/Applications` の `.app` バンドル
（Firefox、Google Chrome、Chromium、Microsoft Edge、Brave）を自動検出する。
見つからない場合は `VELINK_FIREFOX_BIN` / `VELINK_CHROMIUM_BIN` で実行ファイルの
パスを指定する。

## Windows クライアント

### インストール

GitHub Release の最新版から `velink_*-setup.exe`（NSIS インストーラー）をダウンロードして実行する。
`v*` タグの push 時に Release へ自動添付される。タグ前でも Actions の `Release` ワークフローの
成果物 `velink-windows-installer` から取得できる。インストール後はスタートメニューの
「velink」を開くとブラウザ風ウィンドウ（タブ: アプリ / 設定、
アドレスバーつき）が出る。「velink Settings」から設定タブを直接開ける。
アプリタブにはリモート接続パネル（アドレス・パスワード・最近使った接続先）と
Workspace のアプリ一覧が同居しています。

インストーラーは署名されていないため、初回実行時に Windows SmartScreen の警告が表示される。
「詳細情報」→「実行」で続行する。

### 接続先の指定と設定画面

コマンドライン引数 `velink-desktop remote ws://host:port/vnc`、
`velink-desktop remote wss://host/vnc`、または `velink-desktop remote vnc://host[:port]`
（標準 VNC サーバーへの直接接続）を指定すると、その URL が優先される。
URL を省略すると設定ファイルの `endpoint` が使われる。

引数なしで起動するとブラウザ風ウィンドウが開く（タブ: **Apps** / **Settings**）。
リモートタブのアドレスバーに URL を入れて **Connect** を押すと保存して接続する。
設定に `endpoint` が無い `remote` のみ起動も同じウィンドウのリモートタブを開く。
コンソールで入力した有効な URL も保存する。保存に失敗した場合は警告を出して接続を続ける。

設定済みの URL や Keycloak の項目は `velink-desktop settings`、または Windows の
スタートメニューの **velink Settings** から編集できる（ブラウザ風ウィンドウの
設定タブが開く）。この方法で開いた場合は保存しても接続を開始しない。
設定ウィンドウの **Endpoint** には `ws://…/vnc` または `wss://…/vnc` を入力する。
**Issuer**、**Client ID**、**Scope** は Keycloak の設定。**Theme** は **System**（OS に従う）/
**Light** / **Dark** を選べ、選んだ瞬間に画面へ反映され **Save** で `theme` キーとして保存される。
保存できない場合は画面内にエラーが表示される。

設定ファイルは Windows では `%APPDATA%\velink\config.toml`、Linux では
`$XDG_CONFIG_HOME/velink/config.toml`（未設定なら `~/.config/velink/config.toml`）。
Linux で作成・更新したファイルの権限は 0600。設定ファイルは直接編集することもできる。

```toml
endpoint = "ws://host:port/vnc"
theme = "dark" # system（既定）| light | dark
```

### wss:// と Keycloak ログイン（Device Flow）

公開ホスト（例: `wss://velink.kigawa.net/vnc`）には `wss://` で接続する。`wss://` のときだけ
Keycloak の Device Authorization Grant (RFC 8628) でログインし、WebSocket ハンドシェイクに
`Authorization: Bearer <access_token>` を付ける。

```sh
velink-desktop remote wss://velink.kigawa.net/vnc
```

初回手順:

1. 保存済みトークンが無いと **Signing in** ウィンドウが開き、そこに URL と `Code: XXXX-XXXX` が
   表示され、ブラウザが自動で開く（コンソールから起動した場合は従来どおりコンソールにも出る）。
   ブラウザが開かない場合はウィンドウの URL を手動で開く（**Copy** でまとめてコピーできる）。
   ログイン中もアプリが消えたように見えないので、進捗を確認しながら待てる。
2. ブラウザで Keycloak にログインし、表示されたコードを入力（自動入力される場合もある）して承認する。
3. 承認後、クライアントが自動で接続を続ける。**Cancel** でいつでも中止できる。

2 回目以降は保存済みトークンを使い（有効なうちはウィンドウを出さずに即接続）、期限が近いと
`refresh_token` で自動更新する。更新に失敗すると
再ログインする。サーバーが 401/403 を返した場合は保存済みトークンを破棄し、再実行でログインを促す。

トークンの保存先: `%APPDATA%\velink\token.json`（Linux: `$XDG_CONFIG_HOME/velink/token.json`、
未設定なら `~/.config/velink/token.json`、権限 0600）。`access_token` / `refresh_token` は画面やログに出力しない。
設定画面の **Delete saved token** で `token.json` を削除できる。結果は画面内に表示され、
次回の `wss://` 接続時にログインを求められる。

Keycloak 設定（public client、`client_secret` は不要。環境変数が設定ファイルより優先）:

| 項目 | 環境変数 | config.toml キー | 既定値 |
| --- | --- | --- | --- |
| issuer | `VELINK_ISSUER` | `issuer` | `https://user.kigawa.net/realms/develop` |
| client_id | `VELINK_CLIENT_ID` | `client_id` | `velink-desktop` |
| scope | — | `scope` | `openid offline_access` |

Keycloak 側でクライアントの OAuth 2.0 Device Authorization Grant を有効にしておくこと。

### 切断と再接続

- ビューアのタイトルは `Velink — <endpoint> (幅×高さ)`。サーバ側で解像度が変わると
  タイトルも追従するので、複数開いたときに対象を取り違えない。
- 接続中に切断された場合（サーバの再起動、回線の乱れ）は **自動で1回だけ再接続**を試みる。
  再接続中は接続中ウィンドウが出て、**Cancel** で中止できる。
- 初回のハンドシェイクが失敗した（ホストの誤り、接続拒否、認証エラー）場合は再試行しない。
  エラーを表示してブラウザ風ウィンドウの Apps タブに戻り、アドレスを直して再び
  **Connect** できる（エラー文はバナーの **Copy** でコピーできる）。
- メインウィンドウのタイトルは表示中のタブに追従する（例: `velink — Apps · myworkspace`）。

### 注意

- `ws://` は平文・認証なしで、LAN など信頼できる経路専用。公開ホストには `wss://` を使うこと。
- キーボードは US 配列を前提とする。

### インストーラーのビルド（開発者向け）

```powershell
cargo install cargo-packager --locked
cargo build -p velink-desktop --release --locked
cargo packager -p velink-desktop --release --formats nsis
```

インストーラーには `velink-desktop.exe` と `velink-settings.exe` が含まれる。

## macOS クライアント

Apple Silicon (ARM64) の Mac 専用。Intel Mac には対応していない。

### インストール

GitHub Release の最新版から `velink_*.dmg` をダウンロードして開き、
`velink.app` を Applications フォルダにドラッグする。
`v*` タグの push 時に Release へ自動添付される。タグ前でも Actions の `Release` ワークフローの
成果物 `velink-macos-dmg` から取得できる。

インストーラーは署名されていないため、初回起動時は Gatekeeper にブロックされる。
署名なしアプリは macOS のバージョンによっては右クリック→「開く」でも
「壊れているため開けません」と表示される。その場合はターミナルで検疫属性を外す:

```sh
xattr -cr /Applications/velink.app
```

外した後に `velink.app` をダブルクリックで起動する。引数なし起動では
ブラウザ風ウィンドウ（タブ: アプリ / 設定）が開く。

### 接続先の設定

接続先の指定と設定画面の使い方は Windows クライアントと同じ。
設定ウィンドウはターミナルから開ける:

```sh
/Applications/velink.app/Contents/MacOS/velink-desktop settings
```

設定ファイルは `~/.config/velink/config.toml`（`XDG_CONFIG_HOME` を尊重、権限 0600）。
トークンは同じディレクトリの `token.json`。`wss://` の Keycloak ログイン手順も同じ。

### 注意

- キーボードは US 配列を前提とする。
- `velink-shell`（統合ブラウザシェル）は macOS に対応していない。
  macOS ではリモートデスクトップクライアント（`velink-desktop`）のみ提供する。

### DMG のビルド（開発者向け）

Apple Silicon の Mac 上で実行する:

```sh
cargo install cargo-packager --locked
cargo build -p velink-desktop --release --locked
cargo packager -p velink-desktop --release --formats dmg
```
