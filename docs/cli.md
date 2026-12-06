# Velink CLI

`velink` は、環境定義（Manifest）からコンピューティング環境を構築・検証・実行する
コマンドです。要件は [requirements-v3.md](requirements-v3.md) を参照してください。

```sh
cargo build -p velink-cli
./target/debug/velink --help
```

## 基本の流れ

```sh
velink --dir ~/dev/myenv init myenv
velink --dir ~/dev/myenv lock
velink --dir ~/dev/myenv apply
velink --dir ~/dev/myenv verify
```

`--dir` は `workspace.yaml` を含むディレクトリです。省略するとカレントディレクトリを
使います。

### 1. 環境定義を作る

```sh
velink init [--name NAME] [DIR]
```

次の構成を生成します。

```text
workspace/
├── workspace.yaml
├── applications/
│   ├── browser.yaml
│   └── editor.yaml
├── configurations/
├── policies/
├── layouts/
├── snapshots/
└── data/
```

`editor.yaml` のイメージは初期状態では Digest が未固定です。再現性を検証するには
`spec.image.digest` に `sha256:<64 hex>` を設定してください。

### 2. 構成を固定する

```sh
velink lock
```

Manifest の Digest、設定ディレクトリの Digest、データディレクトリの Digest を
`velink.lock` に記録します。既存の `velink.lock` は `.velink/locks/` に履歴として
退避されます。

### 3. 環境を構築する

```sh
velink apply [--dry-run]
```

`data/`、`configurations/`、`.velink/cache/` にアプリケーションごとの保存領域を作り、
マウント計画を表示します。`--dry-run` はディレクトリを作らず計画だけを表示します。

### 4. 再現性を検証する

```sh
velink verify [--data] [--levels]
velink diff
```

`verify` は現在の Manifest / 設定と `velink.lock` を比較します。差分があれば終了コード
1 を返します。`--data` を付けるとユーザーデータ層の Digest も比較します。
`diff` は差分を表示しますが、終了コードは 0 です。

`--levels` を付けると、再現性 Level 1〜5 の判定を出力します（RP-12）。

```text
reproducibility:
  Level 1 application/dependencies   PASS
  Level 2 config/permissions/runtime PASS
  Level 3 user data                  UNVERIFIED
    - data was not compared (pass --data)
  Level 4 workspace                  UNVERIFIED
    - local checks pass; rebuild from the same lockfile on another compatible node to verify
  Level 5 process/memory             UNSUPPORTED
achieved locally: Level 2
```

- Level 1: イメージ Digest の固定と Manifest / Lockfile の一致
- Level 2: 設定 Digest、読み取り専用 rootfs、ネットワーク・ホスト FS・デバイス権限
- Level 3: ユーザーデータの Digest（`--data` 指定時のみ比較）
- Level 4: ワークスペース全体。別ノードでの再構築が必要なため、ローカルでは
  `UNVERIFIED` と表示する
- Level 5: プロセス・メモリ状態（P3、未対応）

Level 1〜2 の判定に失敗した場合、`verify --levels` も終了コード 1 を返します
（通常の `verify` は Digest の差分だけを見ます）。

次の場合は検証エラーになります。

- Manifest が変更されている
- 設定ファイルが変更されている
- イメージ Digest が未固定、または形式が不正
- Lockfile にあるアプリが Workspace から消えている
- 秘密情報らしい名前の環境変数にインライン値を書いている（EC-12）
- 宣言されたイメージ署名を Cosign で検証できない

Manifest で `spec.image.signatures` に公開鍵（ワークスペース内の相対パス）を
宣言すると、`verify` は `cosign verify --key <鍵> <イメージ>` を実行します。
Cosign が無い環境では検証できずエラーになります（見逃さない）。
署名を宣言していないアプリは何も実行されません。
`VELINK_COSIGN_BIN` で Cosign の実行ファイルを指定できます。

### 5. アプリケーションを実行する

```sh
velink run editor
velink run browser --detach
velink run editor --dry-run
```

`--dry-run` は何も起動せず、何を起動するかをだけ表示します
（イメージ、プログラム、引数、マウント、環境変数の名と出所）。
環境変数の値は解決も表示もしません。CI での定義チェックに使えます。

`run` は Manifest の `runtime.placement` に応じてバックエンドを選びます。
Workspace ごとに `local-container` と `remote` を混在させる運用
（Hybrid: RT-14 の workspace 操作範囲）を想定しています。
同一 Workspace に両方の配置を置けます。`lock` / `apply` / `verify` /
`diff` / `status` は配置を問わず全アプリを扱い、`recreate --all` /
`stop --all` / `repair`（無指定時）はローカルコンテナだけを操作して
remote はスキップします。remote への配置は `velink deploy` で行います。

| placement | 動作 |
| --- | --- |
| `auto` | アプリの宣言から推定（`browser`/`gui`→`local-native`、`image`→`local-container`）。アプリが `auto` のときは Workspace の `spec.runtime.placement` が既定値になる。Workspace も `auto` なら同じ推定を使う |
| `local-native` | 信頼済みホストアプリを起動。`spec.browser` はブラウザ、`spec.gui` は汎用 GUI プログラム |
| `local-container` | Rootless Podman で OCI コンテナを起動 |
| `remote` | exkes 上で実行（`velink deploy`）。`runtime.remote` で endpoint / template を宣言する。表示（VDSP）は未実装 |

コンテナ実行には Podman が必要です。別の CLI を使う場合は
`VELINK_CONTAINER_BIN` を設定してください。Docker のように実行ユーザーを
明示する必要がある CLI では、バイナリ名から flavor を判定して
`--user <uid>:<gid>` を使います（Podman は `--userns=keep-id`）。
自動判定を上書きするときは `VELINK_CONTAINER_FLAVOR=podman|docker|other` を
設定します。`VELINK_CONTAINER_LOG=1` でコンテナの標準エラーを表示します。

```sh
VELINK_CONTAINER_BIN=docker velink run editor
```

`WAYLAND_DISPLAY` と `XDG_RUNTIME_DIR` が設定されている場合、コンテナには Wayland
Socket だけがマウントされます。ホストの Wayland Socket をそのまま公開しません。

コンテナイメージは `repository@sha256:<64 hex>` の形式で固定されている必要があります。
未固定の場合は実行を拒否します。

`local-native` でブラウザ以外の GUI プログラムを宣言するには `spec.gui` を使います。

```yaml
spec:
  runtime:
    placement: local-native
  gui:
    program: weston-terminal
    args: ["--font-size=12"]
```

`velink run <app>` は起動中の compositor に IPC で起動を依頼し、仮想ディスプレイ上に
ウィンドウを開きます（`velink launch` の Manifest 版）。`spec.browser` との併用は
不可です。`spec.env` は解決して引き渡します。compositor が起動していない場合は
起動方法を示して終了します。ホスト上で直接動くため隔離境界ではありません。
信頼できるプログラムだけを宣言してください。

### 5a. Hybrid: コンテナとリモートの混在

同一 Workspace に `local-container` と `remote` を並べられます。
`workspace.yaml` の `spec.runtime.placement` は `auto` のままにし、
アプリごとに明示するのが既定の混在形です。

```yaml
# workspace.yaml
spec:
  applications:
    - ref: applications/editor.yaml      # local-container
    - ref: applications/remote-job.yaml  # remote
  runtime:
    placement: auto
```

```yaml
# applications/remote-job.yaml
spec:
  runtime:
    placement: remote
  image:
    repository: docker.io/library/alpine
    digest: sha256:<64 hex>
  command: ["/bin/sh"]
```

アプリの `placement: auto` は Workspace の既定値を継承します。
Workspace も `auto` の場合は宣言から推定します
（`browser`/`gui`→`local-native`、`image`→`local-container`）。
Workspace に `placement: remote` を置くと `auto` アプリは一括で remote 扱いに
なりますが、明示された `local-container` は残るため、混在のまま運用できます。

workspace 全体のコマンドは混在を前提に振る舞います。
`status` は remote の実行状態を `unknown (remote execution; ...)` と表示し、
ローカルのコンテナ一覧と混同しません。
`repair`（アプリ無指定）・`recreate --all`・`stop/suspend/resume --all` は
ローカルコンテナだけを操作し、remote はスキップします。
remote 単体を指定した `run` / `recreate` / `logs` / `exec` / `stop` は
ローカル操作のエラーを返します。remote は `velink deploy` / `velink remote ...` で扱います。

### 5b. 環境変数と秘密情報

Manifest の `spec.env` で、実行時にコンテナ（と `local-native`）へ渡す
環境変数を宣言します。値の出所は3種類です。

```yaml
spec:
  env:
    - name: LOG_LEVEL
      value: debug
    - name: API_TOKEN
      valueFrom:
        env: PROD_API_TOKEN
    - name: DB_PASSWORD
      valueFrom:
        file: secrets/db.txt
```

- `value`: 秘密でない設定だけに使います。
- `valueFrom.env`: 実行するマシンの環境変数を読みます。未設定なら
  `run` は起動せず、何が足りないかを表示します。
- `valueFrom.file`: ワークスペース内の相対パスの内容を読みます。
  ワークスペース外への参照は Manifest の読み込み時に拒否します。
  末尾の改行は取り除きます。

秘密情報らしい名前（`password`、`secret`、`token`、`api_key` など）に
インライン値を書くと `verify` が失敗します（EC-12）。`valueFrom` に
書き換えてください。`velink.lock` は変数名と出所だけを記録し、
値を一切含みません。宣言の変更は `verify` の差分（`env`）として検出し、
Level 2 の判定にも反映します。

### 5c. ファイルの受け渡し

```sh
velink cp ./document.pdf editor:/workspace/document.pdf
velink cp editor:/workspace/result.csv ./result.csv
velink cp ./assets editor:/workspace/assets
```

ホストとアプリケーションの保存層の間でファイル・ディレクトリをコピーします（NA-11 の
保存層部分）。コピー先・コピー元の `app:/mount/path` は、Manifest の `spec.storage` で
宣言したマウントの中だけを指定できます。

- ディレクトリは再帰的にコピーする。既存ディレクトリへは内容をマージする
- ファイルのコピー先が既存ディレクトリなら、その中へ同じファイル名で置く
- マウント外のパス、`..` による脱出、マウント内のシンボリックリンクは拒否する
- コピーは監査ログに記録する

`--live` は保存層を経由せず、稼働中のコンテナへ `podman cp` / `docker cp`
で直接入れ出します（OB-03 の実行中アプリへのライブ転送）。マウント宣言の
外のパスも指定できます。

```sh
velink cp --live ./hotfix.txt editor:/opt/app/hotfix.txt
velink cp --live editor:/opt/app/report.csv ./report.csv
```

- 実行中のコンテナが無ければエラー（保存層コピーはコンテナ無しでも動く）
- `placement: local-container` のアプリだけが対象。ホスト GUI / ブラウザは不可
- 宛先ディレクトリは作成を試みるが、`readOnlyRootFilesystem` ではマウント外に書き込めない
- アプリの全実行中コンテナに反映する。監査ログには `(live)` と記録する

### 5d. exkes へのデプロイ（Remote 実行）

`placement: remote` のアプリは exkes 上で実行します。Velink は desired state
（Workspace と Runtime の作成・起動依頼）だけを書き、Pod の生成・監視は exkes が行います。

```yaml
spec:
  runtime:
    placement: remote
    remote:
      endpoint: https://exkes.kigawa.net
      template: tpl-dev            # exkes runtime_templates.id
      workspace: dev               # 省略時は Velink の Workspace 名
      ttlSeconds: 3600
```

`runtime.remote` は `placement: remote` のときに必須で、`endpoint` は http(s) URL、
`template` は空でないこと、`ttlSeconds` は正の値を検証します（違反は `velink lock` 前の
読み込みで失敗）。endpoint / template / workspace は秘密ではないため `velink.lock` に
そのまま記録し、変更は `verify` の `remote` 差分として検出します。

```sh
velink deploy editor          # 単体。exkes workspace → runtime → start
velink deploy --all           # workspace 内の remote アプリ全部
velink deploy editor --node https://exkes-stg.kigawa.net
velink deploy editor --dry-run
```

- 同じ名前の exkes Workspace が生きた状態（`DELETING`/`DELETED`/`ERROR` 以外）なら再利用し、
  なければ `POST /v1/workspaces` で作成する
- `velink.application` ラベルが一致する生きた Runtime があれば再利用する。
  `STOPPED` は再 `start`、`FAILED`/`EXPIRED`/`DELETING`/`DELETED` は作り直す
- Runtime の作成には `Idempotency-Key` を付けない（exkes はキーを永続するため、後の
  `deploy` で新しい Runtime を作れなくなる）。Workspace 作成だけ固定キーを使う
- 作成・起動した Runtime の id と状態を `.velink/remote.json` に記録する（値は id と状態のみ）
- 新しい exkes Workspace は最初 `CREATING`（placement 未検証）で、その間の Runtime 作成は
  409 になる。`deploy` はこれを検出して「Workspace が READY になったら再実行」と案内する
  （自動待機はしない）

```sh
velink remote status editor
velink remote stop editor
velink remote delete editor
velink remote status --all
```

`remote status` は exkes に問い合わせて状態を表示します（`status` はローカルだけで完結し、
remote は unknown 表示のまま）。`stop` は exkes が非同期に確定するため、`STOPPING`/`STOPPED`
を表示して終わります。`stop`/`delete` は監査ログに残ります。

`velink run <remote-app>` は表示経路（VDSP）が未実装のためエラーにします。`velink deploy`
を使ってください。認証は現在の exkes API が未認証のため、`VELINK_EXKES_TOKEN` を設定した
ときだけ `Authorization: Bearer` を付けます（将来の互換用）。HTTP は `curl`
（`VELINK_CURL_BIN` で差し替え可）で行います。

### 5e. リモートランタイムの端末

exkes の terminal gateway 経由で、デプロイ済み Runtime のシェルに入れます。

```sh
velink remote shell editor
velink remote shell editor --command "uname -a"
velink remote shell editor --cols 120 --rows 40
```

- Runtime が RUNNING であることが必要です（それ以外は待つよう案内します）
- `POST /v1/runtimes/{id}/terminal-sessions` で単回使用トークンを発行し、gateway の
  `/v1/terminal` へ最初のフレームで認証します（URL・ヘッダにトークンを載せない）
- 入力・出力は JSON フレーム（`input` / `output` / `resize` / `exit` / `error`）。
  この層は `velink-runtime::terminal` にあり、将来の端末タブも同じ実装を使います
- gateway は起動直後の Runtime を `terminal session rejected`（1008）で拒否することが
  あります（コントローラが Ready 観測を記録するまでの間）。これは自己解決するため、
  `connect_admitting` がトークンを発行し直して最大 8 回・2 秒間隔で再試行します
- `--command` はコマンドを送って出力を表示し、シェル終了で戻ります
- 接続と実行は監査ログ（`remote-shell`）に残ります。トークンと入出力の内容は残しません

Velink Shell では、環境に関連付けた `placement: remote` のアプリを
**Environment App: 名前** から開くと同じ経路で端末タブになります。タブには環境と
アプリ名だけを保存し、再起動後は同じ環境から Runtime を引き直して再接続します
（プロセス状態の復元ではなく新しいセッションです）。

### 6. スナップショット

```sh
velink snapshot create [NAME]
velink snapshot list
velink snapshot restore NAME
```

`snapshots/<NAME>/` に `data/` と `configurations/` を保存します。`restore` は現在の
`data/` と `configurations/` を置き換えます。

### 7. 環境の持ち出し

```sh
velink export environment.tar
velink export environment.tar --with-snapshots
velink --dir /path/to/new import environment.tar
```

`export` は `workspace.yaml`、`velink.lock`、`applications/`、`configurations/`、
`policies/`、`layouts/` を tar にまとめます。`data/` は含みません。
`snapshots/` は既定で含まず、`--with-snapshots` を付けると含みます
（データ移行時はスナップショット経由で運び、移行先で `snapshot restore` します）。
`import` は既存の `workspace.yaml` がある場合、`--force` なしでは失敗します。

### 8. ロールバック

```sh
velink rollback
velink rollback --to 1730000000000
```

`.velink/locks/` の履歴から `velink.lock` を復元します。環境定義のロールバックと
ユーザーデータのロールバックは独立しています。データは `snapshot restore` を使います。

### 9. 状態確認

```sh
velink status
velink status --json
```

望ましい状態（Manifest / Lockfile の Digest）、現在の設定・データ、稼働中のコンテナを
並べて表示します。ワークスペースに無いコンテナは stray として報告します。
`--json` は CI / 自動化向けの機械可読出力（CL-13）です。
環境変数の宣言は `NAME=出所` の形で表示します（値は表示しません。EC-12）。
ホスト GUI アプリの宣言は `プログラム 引数...` の形で表示します。

ロックファイルがある場合、末尾にローカルで到達している再現性レベルも表示します
（`verify --levels` の要約）。`--json` では `reproducibility` に
`achieved` と各レベルの `state` / `details` を含めます。ロックファイルが無い場合は
`null` です。

### 10. ドリフトの修復

```sh
velink repair
velink repair editor
velink repair --dry-run
velink repair --relock
velink repair --strays
```

定義から再作成できるものだけを冪等に修復します（RC-02 / RC-04 / RC-05）。

- 欠けている設定・データ・キャッシュのディレクトリを作り直す（既存データは消さない）
- `local-container` アプリが停止していれば起動する（`--dry-run` では起動しない）
- ワークスペースに属さない stray コンテナを報告し、`--strays` で停止する
- Manifest が `velink.lock` とずれている場合は自動で採用せず、`velink lock` または
  `repair --relock` を促す。`--relock` を付けたときだけ、現在の Manifest を新しい
  望ましい状態として `velink.lock` を更新する
- イメージ未固定・コンテナ CLI 不在・Remote 配置など、修復できないものは
  `unresolved` として表示し、終了コード 1 を返す
- ホスト GUI アプリ（`spec.gui`）は再起動の対象外だが、プログラムが
  見つからない場合はタイポとして `unresolved` にする

`--dry-run` はディレクトリ作成・コンテナ起動・stray 停止を行わず、変更内容だけを表示します。

### 11. 再構築

```sh
velink recreate editor
velink recreate --all
velink recreate editor --dry-run
```

定義からアプリケーションを作り直します（SS-07）。稼働中のコンテナを停止してから、
同じイメージ・マウントで再作成します。ユーザーデータはコンテナ外にあるため削除されません。

- 実行前に Manifest と `velink.lock` を照合し、ずれていれば停止せずにエラーにする
  （壊れた状態で停止だけが起きるのを防ぐ）
- `--all` はワークスペース内の `local-container` アプリだけを対象にし、
  `local-native` / `remote` はスキップする
- `--dry-run` は停止・起動を行わず、対象だけを表示する
- イメージ未固定・コンテナ CLI 不在はエラーにする

### 12. 停止

```sh
velink stop editor
velink stop --all
velink stop --stray
```

稼働中のコンテナを停止・削除します（SS-06 の CLI 対応）。
`--all` はワークスペース内のコンテナ実行アプリをすべて対象にします。
`--stray` はワークスペースに属さない野良コンテナ（`status` の stray と同じ定義）
だけを対象にします。何も対象がなければ `no running containers`
（`--stray` 時は `no stray containers`）と表示して終了コード 0 で終わります。
アプリケーション名は `--all` / `--stray` を付けるとき省略できます。

```sh
velink suspend editor
velink resume editor
```

稼働中のコンテナを一時停止（cgroup freezer。CPU を消費せずメモリと
ファイルシステム状態は保持）・再開します（SS-04 / SS-05 の CLI 対応）。
`stop` と同じ対象指定（`<app>` / `--all` / `--stray`）が使えます。

```sh
velink logs editor
velink logs editor --tail 50
```

稼働中コンテナのログを表示します（`podman logs` の透過利用）。
複数ある場合は `== 名前 ==` の見出し付きで全て表示します。
何も動いていなければ `no running containers for <app>` と表示して
終了コード 0 で終わります。参照系のため監査ログには残りません。

```sh
velink exec editor -- id -u
velink exec editor -- sh -c 'ls /workspace'
```

稼働中コンテナでコマンドを実行します（`podman exec` の透過利用）。
`--` 以降がそのまま渡されます。非対話式で、stdout と stderr を
合わせて表示します。複数ある場合はログと同様に見出し付きで全て表示します。
コンテナの状態を変え得るため、実行コマンドは監査ログに残ります
（出力は残りません）。何も動いていなければ終了コード 0 で終わります。

### 13. ホストGUIアプリの起動

```sh
velink launch gtk4-demo
velink launch --application terminal weston-terminal --font-size=12
velink launch --socket /path/to/velink.sock weston-terminal
velink launch --env LOG_LEVEL=debug --env API_TOKEN_URL=file:///run/secrets/url weston-terminal
```

稼働中の compositor の仮想 Wayland Display 上で、ホストの GUI プログラムを起動します。
最初に作られたトップレベルウィンドウが Shell のタブとして表示されます（NA-01 / NA-02）。

- `--env KEY=VALUE` で実行環境変数を渡せます（繰り返し可）。`spec.env` の
  `valueFrom` と異なり、その場の値がそのまま送られるため、秘密情報は履歴に
  残るシェル履歴に注意して使ってください
- 信頼済みアプリ専用です。コンテナ隔離はなく、ホストのユーザー権限で動作します
- `WAYLAND_DISPLAY`、`GDK_BACKEND=wayland`、`QT_QPA_PLATFORM=wayland` を設定して起動します。
  仮想ディスプレイへの結線は IPC 由来の環境変数より常に優先され、
  リクエストでホストのディスプレイへ付け替えることはできません
- compositor は XWayland を起動し、`DISPLAY=:<n>` も渡します。Wayland 非対応の
  X11 アプリもタブとして表示できます（ホストアプリのみ。コンテナには X socket を
  渡していません）
- 起動するには `velink-shell` か `velink-compositor` が動いている必要があります
- 失敗時のログは `VELINK_HOST_LOG=1` で表示されます

### 14. セッションへの接続

```sh
velink attach [--socket PATH] [--watch]
```

稼働中の compositor セッションに接続し、ウィンドウ一覧を表示します（SS-02）。
`--watch` を付けると変化があるたびに再表示します（終了は Ctrl+C）。

```sh
# 別端末で共有する常設 compositor を起動する
velink-compositor --wayland-display velink-shared &
# どの端末からでも同じセッションへ接続できる
VELINK_COMPOSITOR_SOCKET=$XDG_RUNTIME_DIR/velink-compositor.sock velink attach
# shell も同じソケットに接続してウィンドウを継承する
VELINK_COMPOSITOR_SOCKET=$XDG_RUNTIME_DIR/velink-compositor.sock velink-shell
```

ソケットの決定順序は `--socket`、`VELINK_COMPOSITOR_SOCKET`、
`$XDG_RUNTIME_DIR/velink-compositor.sock` です。接続先が無い場合は
compositor の起動方法を示して終了します。

## デスクトップアプリからの利用
`velink-desktop containers [DIR]` でブラウザ風ウィンドウの Apps タブが開きます。
ターミナルや CLI の別途インストールは不要で、デスクトップ版単体で使えます
（配布物に CLI 機能を内蔵）。フォルダ欄（アドレスバー）に Workspace ディレクトリを入れ、
**Browse…**（macOS / Windows は OS 標準ダイアログ、Linux は zenity / kdialog が
あれば利用可）でも選択できます。Workspace でないフォルダでは案内が表示されます。
アプリケーションの一覧と状態表示、`Lock` / `Apply`、`Run` / `Stop` / `Logs` を
備えます。一覧の `Kind` は用途別に **Desktop app (VNC)** / **Web** / **Host GUI** /
**Container (terminal)** を色付きドットとラベルで示します。**Connect** は **Desktop app (VNC)** に出ます。実行中ならそのまま
接続パネルと同じビューアを開き、停止中は **Start & Connect** になって
起動 → 状態が `running` になった時点で自動でビューアを開きます（最大 45 秒待ち、
起動しなければ Logs を確認するよう促します）。Web の URL は **Open** で
ホストのブラウザに開きます。一覧と接続が 1 つの流れになります。
**Web** では代わりに **Open** が出て、URL をホストのブラウザで開きます。
`Desktop app (VNC)` は `spec.display.mode: vnc` を宣言したコンテナだけで、
それ以外のコンテナは `Container (terminal)`（Run / Logs のみ）です。
**＋ Register** で新しいアプリを登録できます（名前と種類、URL / イメージ /
コマンドを入力すると `applications/<name>.yaml` を作成し
`workspace.yaml` に追加。コメント等の書式は保持されます）。コマンド欄は
シェルと同じように空白で引数へ分割し、`'...'` / `"..."` の引用符は 1 つの
引数としてまとめます（例: `sh -c "echo hi"` は 3 引数）。
**Desktop app (VNC)** は「デスクトップアプリをコンテナ化したもの」で、イメージが
指定ポート（既定 5900）で VNC を配信する前提です。登録時に `spec.display.mode: vnc`
と `url: vnc://127.0.0.1:<port>` を書き、起動時はそのポートを **ループバック限定**で
公開します（`-p 127.0.0.1:<port>:<port>`、LAN には出ません）。
コンテナアプリは digest 未固定で登録されるので、登録後に **Lock** で pin してから
**Run** してください。Apps タブを表示している間は 3 秒ごとに自動で状態を取り直すので、
**Refresh** なしでも実行状態が追従します（`Ctrl+R` で即時更新、`Ctrl+1/2` でタブ切替）。実行・停止・ログ取得・登録などの重い処理はワーカースレッドで行い、
ウィンドウは固まりません。Workspace ディレクトリは設定ファイルの
`containers_dir` に保存され、次回起動時に復元されます。

```sh
velink-desktop containers ~/dev/myenv
```

`Run` は detach 実行（`velink run --detach` 相当）です。`local-container`
配置にはコンテナ CLI が必要で、Linux では Rootless Podman、
macOS では `podman machine` を起動した Podman か、`VELINK_CONTAINER_BIN=docker`
で Docker Desktop を指定します（`docker` 指定時は `--userns=keep-id` が
未対応のため起動に失敗することがあります。その場合は Podman を使ってください）。
`local-native` の browser 配置は macOS でも動作します（Firefox / Chrome の
.app を自動検出）。`verify` / `diff` / `snapshot` / `repair` などの高度な操作は
CLI のままです。

## まだ実装していないもの

| 項目 | 理由 |
| --- | --- |
| Remote アプリの表示（VDSP） | exkes への配置・起動は `velink deploy` で可能。画面転送と入力転送は未実装 |
| プロセス状態の移行 | CRIU（Level 5、P3） |

`velink run <remote-app>` は、deploy を案内するメッセージを出して終了コード 3 で失敗します。

## 環境変数

| 変数 | 内容 |
| --- | --- |
| `VELINK_CONTAINER_BIN` | コンテナ CLI（既定: `podman`） |
| `VELINK_CONTAINER_LOG` | 設定するとコンテナの stderr を表示 |
| `VELINK_EXKES_TOKEN` | 設定すると exkes への要求に `Authorization: Bearer` を付ける |
| `VELINK_CURL_BIN` | exkes への HTTP に使う curl（既定: `curl`） |
| `WAYLAND_DISPLAY` | コンテナへ渡す Wayland Display |
| `XDG_RUNTIME_DIR` | Wayland Socket の親ディレクトリ |

## 監査ログ

変更を伴うコマンド（`init`、`lock`、`apply`、`run`、`stop`/`suspend`/`resume`、
`repair`、`recreate`、`snapshot create/restore`、`rollback`、`export`、`import`）は、
ワークスペースの `.velink/audit.log` に1行1イベントの JSON を追記します。
参照系（`verify`、`diff`、`status`、`attach`、`snapshot list`）や `--dry-run`
は何も書きません。

```json
{"timestamp":1730000000,"event":"run","detail":"started editor (local-container)"}
```

記録はベストエフォートで、失敗してもコマンドは止めません。環境変数の値や
ファイルの中身など秘密になり得る値は記録しません（名前と件数のみ）。
5MB を超えると `audit.log.1` にローテートします（shell の監査ログと同方式）。

## 現在の再現性レベル

| レベル | 状態 |
| --- | --- |
| Level 1 アプリケーション・依存関係 | イメージ Digest の固定と検証まで実装 |
| Level 2 設定・権限・実行環境 | 設定 Digest、読み取り専用 rootfs、ネットワーク制限を実装（実行は Podman 必須） |
| Level 3 ユーザーデータ | データ層の分離、Digest、スナップショットを実装 |
| Level 4 ワークスペース全体 | `export` / `import` と別ディレクトリ再構築まで実装 |
| Level 5 プロセス状態 | 未対応（CRIU、P3） |

Level 4 の「別ノード」での確認は、同じ `velink.lock` と `environment.tar` を別ホストへ
持っていき、`import` → `velink verify` → `apply` で確認します。
