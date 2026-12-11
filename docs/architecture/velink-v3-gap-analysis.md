# Velink 全体構想（v3）現状照合レポート

> 対象リビジョン: `main` / `2df9d7b`（2026-11-30）
> 照合対象: 提示された「Velink — 次世代コンピューティング環境」全体構想（全21章）
> 既存文書: [要件定義 v2.1](../requirements-v2.1.md) / [アーキテクチャ v2.0 追記](velink-architecture-v2-addendum.md)
> **決定（2026-12-02）: v3 を v2.1 の後継として採用。** 要件は [要件定義 v3](../requirements-v3.md) に定義した。
> 方法: 全 crate のソース、docs、CI 設定、テスト実行結果を確認。GUI の実機操作と性能測定は未実施。

> **追記（2026-12-03）: 本文は 2026-11-30 時点のスナップショットとして残す。**
> 以降の `main` で M0〜M3 の実装が進み、本文の「未着手」表記は古くなった。
> 差分のみここに記す（詳細は各節の追記とコミットを参照）。
>
> - M0 完了: `velink-runtime` crate と `RuntimeProvider` 境界、既存起動を
>   `LocalNativeRuntime` に包む（挙動不変）。
> - M1 完了: `velink-env`（Manifest / `velink.lock` / Digest / verify・diff /
>   snapshot・rollback・export・import）と `velink` CLI の最小実装。
> - M2 配線完了: rootless Podman による GUI コンテナ（read-only rootfs、
>   `/workspace`・`/config`・`/cache` 分離、仮想 Wayland Socket のみ渡す）。
>   実機確認は残る。`velink launch` / `spec.gui` / palette による
>   信頼済みホスト GUI 起動も追加（隔離境界ではない）。
> - M3 完了: `velink status`（`--json` 付き、drift・stray 検出）、`stop` /
>   `suspend` / `resume` / `recreate` / `repair`、Cosign 署名検証の配線、
>   再現性 Level 1〜5 の判定出力。
> - 追加: `spec.env`（実行時注入、秘密は `valueFrom` のみ。lockfile と
>   `status` 出力は名と出所だけで値を含まない）、`export --with-snapshots`、
>   `velink cp`（宣言済み storage mount とのファイル授受）、
>   `velink logs`、`run --dry-run`、CLI 変更操作の workspace 監査ログ
>  （`.velink/audit.log`）。
> - 追記（2026-12-03）: タッチ入力を IPC `Touch` と compositor の
>   `wl_touch` 転送で実装。実機タッチ環境での確認は残る。
> - 追記（2026-12-03）: 信頼済みホスト GUI の往復を拡充。`spec.gui` の宣言は
>   lock・verify（drift）・`status` 表示・`repair` の存在確認・`velink run`
>   まで配線済み。`LaunchHost` IPC は env を運び、仮想 display 結線が
>   常に優先される（host display への付け替え不可）。実 compositor
>   バイナリ経由の E2E が通る。`velink launch --env` で場当たり指定も可。
> - 追記（2026-12-03）: 運用系 CLI を追加。`velink exec`（稼働コンテナで
>   コマンド実行、コマンドのみ監査）、`status` の env・gui 宣言表示、
>   端末タブの OSC 0/2 タイトル反映。shell 側は modal ダイアログ、
>   accessibility 対応、palette からのホストアプリ起動・再起動、desktop の
>   standalone GUI（status/run/stop/logs/lock/apply）まで到達。
> - 追記（2026-12-03）: コンテナ CLI の flavor 判定を追加し、Podman の
>   `--userns=keep-id` と Docker の `--user <uid>:<gid>` を切り替える。
>   この環境の Docker で `init → lock → apply → verify → run → logs →
>   status → stop` を実機確認した（Podman 実機は引き続き未確認）。
> - 追記（2026-12-03）: アクセシビリティ（UI-11）。Shell で accesskit を
>   有効にし、タブ・ペイン・パレットの入力欄に名前を付けた。スクリーン
>   リーダー（AT-SPI）での実機確認は残る。
> - 追記（2026-12-03）: モーダルダイアログ（UI-14）。compositor が
>   xdg_wm_dialog_v1 と toplevel の親を追跡し、Shell は親タブの中央に
>   重ねて描画、modal 中は背後のポインタとキーボードを遮断する。
>   実アプリのダイアログでの確認は残る。
> - 追記（2026-12-03）: GUI コンテナの実描写を確認（Docker + foot）。
>   その過程で SHM バッファの `offset` を無視していた compositor の
>   バグを修正（複数バッファを 1 プールに置くクライアントで画面が
>   真っ黒になっていた）。
> - 追記（2026-12-03）: compositor に XWayland を統合。`velink launch` で
>   X11 専用アプリも仮想ディスプレイ上のタブとして表示できる（`DISPLAY` を
>   起動環境へ渡す）。X11 ウィンドウの最初のバッファは association より前に
>   commit されるため、いったん保持して取り込む。コンテナへは X socket を
>   渡していない。
> - 追記（2026-12-03）: X11 のクリップボードをブリッジ（OB-07）。X11 クライアントが
>   選択を持てばホストのクリップボードへ取り込み、ホスト側の内容は X11 の
>   selection として提供する。`xclip` を使った双方向のテストがある。
> - 追記（2026-12-03）: frame callback を約 60Hz の表示ティックに揃えた（GP-04 の初歩）。
>   commit 直後に done を返していたため、クライアントがビジーループで描画できた
>   （400ms で 400 回超）。実測で ~60 回/秒に制限されるテストを追加。
> - 追記（2026-12-03）: タブをペインの端へドラッグして分割配置できるようにした（UI-08）。
>   移動元のペインは畳み、ドラッグ先の左右/上下に新しいペインを作る。タブストリップ内の
>   並べ替えは従来どおり。
> - 追記（2026-12-03）: SHM フレームをダメージ領域だけ転送するようにした（GP-04）。
>   クライアントの `wl_surface.damage` を union し、`buffer_scale` を掛けてバッファ
>   座標に直し、その領域の行だけを tight にコピーして IPC に載せる。初回・リサイズ・
>   damage 無し・transform 非 Normal は全画面にフォールバックする。シェルは
>   `TextureHandle::set_partial` で差分を反映し、テクスチャ未作成のときは
>   `GetFrame { full: true }` で最後の全画面フレームを要求する。
> - 追記（2026-12-03）: シェルが可視ウィンドウ集合を compositor に通知するようにした
>   （GP-07）。非表示タブ（他ワークスペースを含む）のクライアントには frame callback を
>   渡さず、commit 時のバッファコピーもしない。再表示時は保持していた最新バッファを
>   その場で全画面キャプチャし、待たせていた callback を次のティックで返す。
> - 追記（2026-12-03）: シェルのウィンドウテクスチャに予算を設けた（GP-06）。
>   合計 32M ピクセル（RGBA で約 128 MiB）を超えたら、非表示ウィンドウの
>   テクスチャを最終使用時刻の古い順に解放する。可視ウィンドウは解放せず、
>   再表示時は全画面フレームを取得し直す。
> - 追記（2026-12-03）: GUI を持たない `local-container` アプリを Terminal タブで
>   起動できるようにした。Manifest の `command` と `image`（固定 Digest）、storage
>   マウント、`spec.env`、network 制限を GUI コンテナと同じ規則で `run -it` に渡す。
>   Wayland Socket は渡さない。Terminal タブのコマンドはセッションに保存されるため、
>   再起動時は同じ定義から再実行される。
> - 追記（2026-12-06）: X11 の override-redirect ウィンドウ（メニュー・ツールチップ）を
>   タブではなく親ウィンドウのポップアップとして重ねるようにした。XWayland は子を親より
>   先に associate することがあるため、親の登録まで保留し、登録後にオフセットを確定する。
>   親は透明ヒント（WM_TRANSIENT_FOR）、無ければフォーカス中の X11 ウィンドウを使う。
>   検証: `tests/xwayland_popup.rs`（python-xlib でメニューを作成）。
> - 追記（2026-12-06）: Secret Store（SE-08 / EC-12）。`valueFrom.secret: NAME` で
>   `.velink/secrets.json`（0600、export 対象外）から値を解決する。CLI は
>   `velink secret set`（値は標準入力）/ `list`（名前のみ）/ `rm`。lockfile には
>   `secret:NAME` の出所だけが載り、監査ログにも値は残らない。未登録の名前は
>   `run` を起動せず `velink secret set` を案内する。実機でコンテナ内への注入を確認。
> - 追記（2026-12-06）: ショートカットの再設定（UI-10）。設定ダイアログに
>   アクション別の入力を追加し、`settings.json` の `shortcuts` に
>   `{"tab.new": "Ctrl+J"}` の形で保存する。空白は既定、解析できない値は
>   保存時に既定へ戻す。`shortcuts::resolve` が既定と上書きを束ね、
>   未知のアクションはショートカットを持たない（誤爆しない）。
> - 追記（2026-12-06）: `velink cp --live` を追加（OB-03）。稼働中のコンテナへ
>   `podman/docker cp` で直接入れ出し、宣言マウント外のパスも扱える。
>   実行中コンテナが無ければエラー。`ContainerRuntime::copy_into_application` /
>   `copy_from_application` に分離し、stub で引数順を検証。
> - 追記（2026-12-05）: Hybrid（RT-14）の workspace 操作範囲。アプリ配置は
>   明示 → Workspace の `spec.runtime.placement` 既定 → 宣言からの推定
>   （browser/gui→local-native、image→local-container）の順で解決する。
>   同一 Workspace に `local-container` と `remote` を混在でき、`lock` / `apply` /
>   `verify` / `diff` / `status` / `export` / `import` は全アプリを扱う。
>   `repair`（無指定）・`recreate --all`・`stop/suspend/resume --all` はローカル
>   コンテナだけを操作し remote はスキップ、`status` は remote の実行状態を
>   unknown としてローカルの観測と混同しない。remote の実実行（exkes）は未対応。
> - 追記（2026-12-06）: M4 の第一段。`runtime.remote`（endpoint / workspace /
>   template / TTL）を宣言・lock・verify に載せ、exkes API
>   （`/v1/workspaces`、`/v1/workspaces/{id}/runtimes`、`start`/`stop`/`delete`）に
>   対して `velink deploy` と `velink remote status|stop|delete` を実装。desired state
>   だけを書き、Pod は exkes が管理する。配置済み Runtime は `.velink/remote.json` に
>   記録する。表示転送（VDSP）は未実装なので `velink run` は deploy を案内して失敗する。
> - 未着色のまま残る本文の表（§1 の Runtime・CLI 行、§2.4、§2.5、§2.12、
>   §2.16 の P0 行など）は、スナップショット時点の記述として読むこと。

## 0. 結論

- **UI 統合レイヤは既に v3 構想の入口に到達している。** タブ、Workspace、Split View、Command Palette、仮想 Wayland Compositor、ウィンドウ単位の描画・入力転送、ポップアップ、クリップボードは動作する実装がある。
- **v3 の中心である「OCI コンテナ化」「宣言的環境管理」「再現性」はほぼ未着手。** 現在の GUI アプリ実行はホスト上での直接起動であり、v3 が求める隔離・再現性・ノード移植性を満たさない。
- **したがって v3 は既存実装の延長ではなく、Runtime 層の追加が本丸。** Shell / Compositor / IPC は再利用でき、捨てる必要はない。
- 既存の v2.1 文書と v3 構想は、優先順位と実行基盤の点で**明確に衝突していた**（第5節）。
  **2026-12-02 に v3 を v2.1 の後継として採用**し、[要件定義 v3](../requirements-v3.md) に統合した。

現状を一言で表すと、**「Velink Shell はできている。Velink Runtime はまだ無い」**。

## 1. 現在の実装地図

| コンポーネント | パス | 行数目安 | 役割 | 状態 |
| --- | --- | ---: | --- | --- |
| Shell | `apps/shell` | 5,250 | egui 製の統合 UI。タブ、Workspace、Split、Palette、履歴、ブックマーク、設定、監査 | ✅ 動作 |
| Core モデル | `crates/velink-core` | 970 | ID 体系、Tab/Workspace/Layout、ブラウザ起動 | ✅ 動作 |
| IPC | `crates/velink-ipc` | 670 | JSON ヘッダ + バイナリペイロードの Unix Socket プロトコル | ✅ 動作 |
| 仮想 Wayland Compositor | `crates/wayland-compositor` | 2,150 | Smithay ヘッドレス合成、xdg-shell、Seat、SHM フレーム、クリップボード | ✅ 動作 |
| Remote Desktop クライアント | `apps/desktop` | 1,740 | VNC over WebSocket クライアント、OIDC、Windows インストーラー | ✅ 動作 |
| Remote Desktop サーバー | `crates/velink-remote` | 560 | Kubernetes Pod 内の Xvfb + XFCE + TigerVNC → WebSocket | ✅ 動作 |
| コンテナ Runtime | — | 0 | Podman / containerd / OCI | ⬜ 無し |
| 宣言的環境管理 | — | 0 | Manifest / Lockfile / reconcile / verify | ⬜ 無し |
| CLI | — | 0 | `velink init/lock/apply/...` | ⬜ 無し |

テストはこの環境で **92 件が通過**（core 11、ipc 12、shell 46、desktop 19、remote 4）。
`wayland-compositor` はホストに `libxkbcommon-dev` が無いためリンクできず未実行（CI は導入済み）。
`cargo test --workspace` をローカルで回すには `libxkbcommon-dev` が必要。

## 2. 構想章ごとの照合

凡例: ✅ 実装済み / 🟡 部分実装 / 📄 設計のみ / ⬜ 未着手

### 2.1 関連プロジェクト（第4章）

| プロジェクト | 現状 |
| --- | --- |
| Velink | 🟡 Shell と Compositor は実装済み。Runtime 統合は無し |
| exkes | ⬜ API 連携なし。Kubernetes への VNC Pod 配置のみ |
| keruta / Klestra / Fortis / Qorynth / kivra / Nexyra | ⬜ 参照なし |

v3 の「各プロジェクトは独立、Velink で統合」という方針自体は妥当。ただし現状の Velink は
**他プロジェクトへの依存がゼロ**で、統合インターフェースも未定義。

### 2.2 デスクトップアプリのコンテナ化（第5章）

| 種類 | 構想 | 現状 |
| --- | --- | --- |
| Web アプリ | Browser Runtime | ✅ 外部ブラウザをタブ表示。起動ごとの使い捨てプロファイルはプロセス終了・compositor 終了時に削除し、起動時に死んだ pid の残骸も掃除する（EB-04）。kill されたクライアントのウィンドウは一覧から消え、タブは閉扱い＋再起動可能になる（EB-12、`tests/client_crash.rs`） |
| Linux GUI アプリ | OCI コンテナ | 🟡 ホスト直接起動（Wayland / XWayland）とコンテナ起動の配線・実機確認済み。隔離はコンテナ側 |
| Linux CLI アプリ | OCI コンテナ | ✅ CLI のみの `local-container` アプリは、GUI と同じマウント・env・ネットワーク制限で `run -it` の Terminal タブになる（実機は Docker で確認） |
| GPU アプリ | GPU 対応コンテナ | ⬜ |
| Windows アプリ | Wine / VM | ⬜ |
| バックグラウンドサービス | OCI コンテナ | ⬜ |
| AI エージェント | 隔離実行環境 | ⬜ |
| 外部ブラウザ | 独立 Browser Runtime | ✅ |

現在の起動経路は `velink_core::launch_local_browser_with()` がホストの Firefox/Chromium を
`WAYLAND_DISPLAY` 付きで起動するだけ。コンテナ構成図にある
`OS Userspace` / `System Libraries` / `Runtime Agent` / `Mounted Workspace` は存在しない。
Snap 版ブラウザは仮想ソケットに到達できないため明示的に拒否している（`is_snap_wrapper`）。

### 2.3 ユーザーインターフェース（第6章）

| 項目 | 状態 | 根拠・差分 |
| --- | --- | --- |
| Web Tab | ✅ | 内部スタートページ + 外部ブラウザタブ |
| Native Application Tab | 🟡 | `velink launch` / Command Palette の **Open Host App** でホスト GUI（Wayland / XWayland）を起動しタブ化できる。起動コマンドはセッションに保存。Manifest の `spec.gui` は `velink run` で起動できる |
| Terminal Tab | ✅ | ローカル PTY タブ（VT パーサ・画面描画・IME・日本語入力・スクロールバック・ペースト・OSC タイトル・代替画面・256 色・修飾／カーソル制御・キーボード修飾・DEC 罫線・DECCKM／IRM・タブストップ・RIS/DECALN/ED 3・マウスレポーティング・フォーカス／OSC 52・DECOM・DECRQM・RI/IND/NEL・REP・タイトルスタック・OSC 4/10/11・DCS/APC 消費無視・同期出力追跡・OSC 8 ハイパーリンク・SGR 点滅・範囲選択コピー・カーソル点滅・スクロールバック検索・ビジュアルベル・フォントズーム・下線色・隠し文字・上線）。コンテナ端末は今後の範囲 |
| Browser Runtime Tab | ✅ | 外部ブラウザタブとして実装 |
| Workspace Tab | 🟡 | Palette とキーボード操作のみ。管理画面は無い。Palette から環境定義を関連付け、そのアプリを起動できる。フォーカス中のタブは **Move Tab to Workspace** で別の Workspace へ移動できる（WS-09） |
| AI Tab | ⬜ | 未実装 |
| Hybrid UI | 🟡 | egui ウィンドウ + ネイティブオーバーレイ |
| GPU Compositor | 🟡 | 最終合成は glow(OpenGL)。コンテンツは CPU の SHM コピー |
| ウィンドウ単位の描画 | ✅ | ウィンドウごとのテクスチャ。クライアントの damage 領域だけを転送し、非表示ウィンドウは更新を止める |
| 複数ウィンドウ・タブ | ✅ | タブ、Split View（入れ子可）、ポップアップ |
| ポップアップ・ダイアログ | ✅ | xdg_popup の親子・オフセット・グラブに加え、xdg-dialog の modal と親付き toplevel を親タブ上の中央オーバーレイとして表示。Modal 中は背後の入力を遮断。X11 の override-redirect（メニュー・ツールチップ）も親ウィンドウに重ねる |
| キーボード・マウス | ✅ | evdev キーコード、修飾キー、ポインタ、ホイール |
| タッチ | 🟡 | IPC `Touch` → compositor の `wl_touch` 転送を実装。実機確認は残る |
| IME | ✅ | egui の IME イベントを text-input プロトコルで転送（実ブラウザ確認は残る） |
| アクセシビリティ | 🟡 | eframe/egui の accesskit を有効化。タブ・ペイン・パレットに名前を付与。AT-SPI 実機確認は残る |
| 最小限の操作 UI | ✅ | Content First / Chrome on Demand |

UI の骨格は v3 構想とほぼ一致している。不足は **AI / タッチ / 汎用ネイティブアプリ起動の実機確認**。
Terminal タブはシェル統合まで完了し、DEMO 02 の端末操作が可能になった。

### 2.4 コンテナの再現性（第7章）

| 項目 | 状態 |
| --- | --- |
| OCI イメージの Digest 固定 | ⬜ |
| ベースイメージ・依存関係の固定 | ⬜ |
| 読み取り専用ルートファイルシステム | ⬜ |
| 宣言的なアプリケーション定義 | ⬜ |
| Environment Lockfile | ⬜ |
| 設定・データ・実行環境の分離 | ⬜ |
| Content Addressable Storage | ⬜ |
| イメージ署名・整合性検証 | ⬜ |
| スナップショット・復元 | ⬜ |
| 構成ドリフトの検出と修復 | ⬜ |

再現性 Level 1〜4 はいずれも未達。現状で「再現」に近いのは
`~/.config/velink/session.json` に UI 状態（Workspace、タブ、レイアウト）を保存する部分だけで、
アプリケーション・設定・データの再現ではない。

### 2.5 Computing Environment as Code（第8章）

`workspace.yaml`、`velink.lock`、`applications/*.yaml`、`policies/`、`layouts/` に相当するものは無い。
`session.json` は UI スナップショットであり、Manifest でも Lockfile でもない。
**この章は丸ごと新規実装が必要。**

### 2.6 Reconciliation Engine（第9章）

📄 設計のみ（v2 追記の状態モデルに記述はあるが、コードは無い）。
現状の「再構築」は、タブを閉じて再度ブラウザを起動する手動操作のみ。

### 2.7 セッション管理（第10章）

| 操作 | 状態 | 補足 |
| --- | --- | --- |
| Create | ✅ | ブラウザ起動 + ウィンドウ登録 |
| Attach | ✅ | `velink attach` で別端末から同一 compositor セッションへ接続。VNC 再接続可 |
| Detach | ✅ | Shell の Detach（`Ctrl+Shift+Q`）で compositor とウィンドウを残したまま Shell を終了し、次回起動で同じウィンドウへ再参加（SS-03）。VNC はサーバー側で継続 |
| Suspend / Resume | ✅ | Shell の **Suspend/Resume Focused App**（`Ctrl+Alt+S` / `Ctrl+Alt+R`）でフォーカス中のタブを停止・再開（SS-04 / SS-05）。ホストプロセスは SIGSTOP で子孫ごと、コンテナは `pause` / `unpause`、ローカルターミナルは PTY のプロセステリーを停止。停止中は最後のフレームを表示したまま描画も入力も止まり、タブ名に `[paused]` が付く（保存名は不変） |
| Stop | ✅ | ウィンドウクローズ・`velink stop`・compositor 終了時の一括停止 |
| Recreate | ⬜ | 定義が無いため不可能 |
| Snapshot / Restore | ⬜ | 未対応 |
| Migrate | ⬜ | 未対応 |
| Checkpoint | ⬜ | 未対応 |

v2 追記が定義する `runtime_generation` / `session_epoch` / `connection_epoch` /
`display_epoch` / `focus_epoch` のうち、フレームの generation に加え、
セッション世代の無効化を実装した（`drop_session`）。
compositor の再起動でウィンドウ番号は 1 から振り直されるため、
死んだセッションの window / surface / texture / focus / pending-launch ID を
すべて破棄し、タブは再起動対象として closed に戻す。
ID 単調増加と不明ウィンドウ入力破棄と合わせ、古い入力が別窓へ届かない。

終了時は `Shutdown` IPC で所有する全アプリを停止してから compositor が
終了する。shell の所有セッション破棄は fire-and-forget で要求を送り、
応答を待たずに後始末へ進む（応答待ちで固まらない）。
compositor 側の `Shared` Drop も最終手段として停止する。
取り残されたコンテナは `velink status` の stray として検出できる。

### 2.8 実行モード（第11章）

| モード | 状態 |
| --- | --- |
| Local | ✅ ホスト直接実行 |
| Remote | 🟡 `velink deploy` で exkes に Workspace / Runtime を作成・起動できる（アプリ単位）。画面・入力転送（VDSP）は未実装 |
| Hybrid | 🟡 同一 Workspace にローカルコンテナと remote を混在でき、宣言・lock・apply・verify・status・主要操作が通る。remote の実実行（exkes）は未対応 |
| Distributed | ⬜ 配置判断・スケジューリング無し |

### 2.9 OS 機能の抽象化（第12章）

| 機能 | 状態 | 補足 |
| --- | --- | --- |
| GUI 描画 | ✅ | 仮想 Wayland + SHM フレーム |
| 入力 | ✅ | キーボード・ポインタ・タッチ＋IME 確定/preedit |
| ファイル | ✅ | `velink cp` でホストと保存層（宣言済みマウント）の間をコピーできる。`--live` で稼働中のコンテナへ `podman/docker cp` で直接入れ出しできる（マウント外のパスも可） |
| 音声 | ⬜ | PipeWire 連携無し |
| マイク / カメラ | ⬜ | 未対応 |
| クリップボード | ✅ | data_device 経由でホストと同期。XWayland 経由の X11 クライアントとも双方向に連携 |
| 通知 | ⬜ | 未対応 |
| USB | ⬜ | 未対応 |
| 認証 | 🟡 | Remote の OIDC のみ。ローカルは無認証 |
| アプリ間通信 | ⬜ | 未対応 |
| GPU | ⬜ | DMA-BUF / Vulkan 共有無し |

### 2.10 セキュリティ（第13章）

| 領域 | 状態 | 補足 |
| --- | --- | --- |
| コンテナ隔離 | ⬜ | ブラウザはホストと同一ユーザーで動作 |
| MicroVM | ⬜ | 無し |
| ホスト FS 制限 | ⬜ | ブラウザは通常のホームディレクトリにアクセス可能 |
| ネットワークポリシー | 🟡 | `LaunchSpec::from_resolved` が Manifest の `network` を CLI・compositor・shell ターミナルの3経路で同一に適用（restricted→none / bridge / host）。宣言と実行の対応は一本化済み |
| デバイス許可 | 🟡 | マイク・カメラ・ホスト FS は `deny` 以外を起動時に拒否（黙って無視しない）。コンテナ自体がデバイスを渡さないため既定 deny が実効。クリップボードは `deny` のウィンドウをフォーカス基準で双方向遮断（Wayland/X11 共通）。`allow` は無記録ブリッジ。`ask` は export を shell 承認ダイアログで止める（app・バイト表示、Allow/Deny、30秒失効は fail-closed、承認/拒否/失効を監査）。import 側の `ask` はブリッジ＋監査のまま |
| 認証 | 🟡 | `wss://` の Remote のみ OIDC。ローカルは無し |
| 認可 | 🟡 | Remote の `X-Forwarded-User` 許可リストのみ |
| Secret Store | 🟡 | ワークスペースの `.velink/secrets.json`（0600）に保存し、`valueFrom.secret` で名前参照（SE-08 / EC-12）。`velink secret set/list/rm`。OS 資格情報ストアや OpenBao は未対応 |
| イメージ署名 | ⬜ | コンテナ自体が無い |
| 通信暗号化 | 🟡 | Remote は前段 TLS。ローカルは Unix Socket (0600) |
| 監査 | ✅ | Shell の操作・URL と CLI の変更操作を JSONL 記録。CLI は `.velink/audit.log` に追記（秘密値は記録しない） |
| ホスト Wayland Socket 非公開 | ✅ | 専用の仮想 Compositor を経由 |

**最重要のセキュリティ差分**: v3 は「ホストファイルシステム deny」を前提にしているが、
現在のブラウザはホストユーザー権限そのままで動く。ここはコンテナ化なしには解決しない。

### 2.11 環境のバージョン管理（第14章）

⬜ 未着手。Git はリポジトリ管理に使っているだけで、環境定義のバージョン管理ではない。

### 2.12 CLI（第15章）

⬜ 全コマンド未実装。実行は `cargo run -p velink-shell` と
`cargo run -p velink-desktop -- remote ...` のみ。

### 2.13 採用技術候補（第16章）

| 技術 | 状態 |
| --- | --- |
| OCI / containerd / runc / crun | ⬜ |
| Wayland / Smithay | ✅ 仮想 Compositor として採用済み |
| XWayland | ⬜ 仮想側では未提供 |
| Vulkan / OpenGL | 🟡 Shell の最終合成のみ |
| DMA-BUF | ⬜ |
| PipeWire | ⬜ |
| WebRTC / QUIC | ⬜（Remote は WebSocket + 生 RFB） |
| Nix / BuildKit | ⬜ |
| CRIU | ⬜ |
| Git | 🟡 環境定義の版管理には未使用 |
| Kubernetes | 🟡 VNC Pod の配置のみ |
| Cosign / OpenBao | ⬜ |

### 2.14 既存システムとの差別化（第17章）

現時点で Velink が実際に他と差別化できているのは **「Web と外部ブラウザを統合タブ UI で扱う」** 点のみ。
アプリ単位隔離、宣言的環境管理、環境全体の再現、ローカル・リモート統合、
分散リソース活用、AI 統合は未達。

### 2.15 開発ロードマップ（第18章）への当てはめ

| v3 Phase | 完了 | 部分 | 未着手 | 実質進捗 |
| --- | ---: | ---: | ---: | --- |
| 1 基礎実装（5項目） | 3 | 0 | 2 | Native Tab / 描画 / 入力 / 起動停止は可。**GUI コンテナが無い** |
| 2 再現性（6項目） | 0 | 0 | 6 | 0% |
| 3 リモート実行（5項目） | 0 | 2 | 3 | VNC 映像と再接続の原型のみ |
| 4 実用化（6項目） | 0 | 3 | 3 | クリップボード、認証、永続化の一部 |
| 5 次世代機能（6項目） | 0 | 0 | 6 | 0% |

Phase 1 の「Native Application Tab」はブラウザに限定されているため、汎用アプリとしては未完了と数えた。
v3 のチェックリスト表記（0/28）は実態より悲観的で、少なくとも UI と入力の項目は完了している。

### 2.16 卒業までの優先度（第19章）

| 優先度 | 項目 | 状態 |
| --- | --- | --- |
| P0 | Web・デスクトップアプリの統合 | 🟡 ブラウザのみ |
| P0 | GUI アプリのコンテナ化 | ⬜ |
| P0 | 宣言的な環境定義 | ⬜ |
| P0 | コンテナの再現性 | ⬜ |
| P0 | リモート実行 | 🟡 VNC のみ |
| P0 | セッション継承 | 🟡 Remote のみ |
| P0 | 別ノードでの環境再構築 | ⬜ |
| P1 | GPU | ⬜ |
| P1 | 環境バージョン管理 | ⬜ |
| P1 | スナップショット・復元 | ⬜ |
| P2 | AI 統合 | ⬜ |
| P2 | 完全分散インフラ | ⬜ |
| P3 | ライブマイグレーション | ⬜ |
| P3 | Windows アプリ | ⬜ |

**P0 は 7 項目中 0 項目が完了**（部分実装 3）。ここが卒業までの本線。

### 2.17 最終成果発表 DEMO（第20章）

| DEMO | 状態 | 現状で言えること |
| --- | --- | --- |
| 01 環境構築 | ⬜ | ノードに何も入れず環境定義から構築する経路が無い |
| 02 統合操作 | 🟡 | Web + 外部ブラウザ + GUI ウィンドウ + Terminal は統合済み。IDE/AI は無い |
| 03 端末切り替え | 🟡 | VNC Pod に別端末から再接続は可能。ローカルアプリの継承は不可 |
| 04 実行環境の破棄 | 🟡 | タブを閉じればプロセスは終了。Runtime 単位の破棄 UI は無い |
| 05 完全再構築 | ⬜ | 定義が無い |
| 06 再現性の証明 | ⬜ | Digest 検証の対象が無い |

DEMO 03 と 04 は、既存の VNC 経路を使って「見せられる」状態に近い。
DEMO 01 / 05 / 06 は宣言モデルとコンテナ Runtime が揃うまで不可能。

## 3. 主要ギャップ（影響の大きい順）

1. **Runtime 抽象が無い**
   起動・停止・再接続・スナップショットが `launch_local_browser_with()` に直結している。
   ここに Podman / exkes を差し込む継ぎ目が無い。v3 のほぼ全項目がこの一点に依存する。

2. **宣言モデルが無い**
   Application / Workspace / Lockfile が無いため、`apply` / `diff` / `verify` / `rollback` の
   対象が存在しない。UI 状態の `session.json` を Manifest と混同しないこと。

3. **コンテナ隔離が無い**
   セキュリティ章の前提（ホスト FS deny、ネットワークポリシー、読み取り専用 rootfs）が
   すべて絵に描いた餅になっている。Snap ブラウザを拒否する必要も、コンテナ化すれば減る。

4. **再現性の検証手段が無い**
   イメージ Digest、設定 Digest、データ整合性を出す仕組みが無い。DEMO 06 の前提。

5. **セッション所有権の明確化（対応済み）**
   v2 追記の状態モデルに基づき、セッション断で compositor 由来の ID をすべて
   無効化する（`drop_session`）。`focus_epoch` 相当としてフォーカスも破棄し、
   再接続時の古い入力破棄を保証する。完全な世代カウンタは将来の VDSP で扱う。

6. **GPU / 映像転送が初期実装のまま**
   コンテンツは SHM → CPU コピー → egui テクスチャ。DMA-BUF も H.264 も無い。
   Remote は非圧縮 RFB で、帯域効率は悪い。

7. **CLI と配布物が無い**
   `velink` バイナリが無く、環境定義を配る・検証する・別ノードで再現する導線が無い。

## 4. 今すぐ再利用できる資産

- `crates/velink-ipc` の「ヘッダ + バイナリペイロード」設計は、VDSP の Control / Video の
  原型としてそのまま使える。名前とメッセージ種別を拡張すればよい。
- `WindowRegistry` の `ManagedWindowId` / `parent` / `popup` / `generation` は、
  v2 追記の `ManagedWindowId + generation → SurfaceId + display_epoch` に対応済み。
- `velink-core` の `LaunchRequestId → RuntimeInstanceId → GuiSessionId → ManagedWindowId → SurfaceId`
  の ID 連鎖は既に型として存在する。Runtime を差し替えても UI 側の対応付けは維持できる。
- `session.rs` のスキーマは、将来の `workspace.yaml` / `lockfile` の前身として移行できる。
- Remote の OIDC クライアントと Kubernetes 配置は、exkes 統合時の認証・配備の参考になる。

## 5. v2.1 と v3 の衝突点と決定

| 論点 | v2.1 | v3 | v3 での決定 |
| --- | --- | --- | --- |
| 最初に作るもの | Browser Shell → 外部ブラウザ MVP | GUI アプリのコンテナ化 + 宣言的再構築 | **v3 を採用。Phase 0 として既存 MVP を維持し、Runtime 抽象を先に切る** |
| コンテナ実行 | Rootless Podman | containerd / runc も候補 | **Rootless Podman を第一実装**。containerd は exkes 側の Adapter |
| 表示転送 | VDSP / H.264 / QUIC | Wayland + WebRTC/QUIC | **VDSP の論理契約を維持**し、Transport を差し替え可能にする |
| 独自 Web Engine | Phase 5 / P2 で開発 | 明示的な要求なし（Browser Runtime で代替） | **P2 のまま据え置き**。v3 の P0 に含めない |
| Lapis | 開発ワークスペースの中核 | 言及なし（代わりに kivra） | **P2 の任意統合に降格**。Terminal / Editor はコンテナアプリでも可 |
| AI | AI Agent 連携（Lapis 経由） | kivra / AI Tab | **AI は P2**。Runtime 抽象の上に載せる |
| Native Tab | ブラウザ + 将来の GUI | 汎用 GUI アプリ | **起動 API をブラウザ限定から汎用化**する |

v2.1 の要件 ID は v3 に引き継ぎ、移行表を
[要件定義 v3 の第11節](../requirements-v3.md#111-要件-id-の対応) に置いた。
v2.1 は履歴として保持し、新規の設計・実装では v3 を参照する。

## 6. 推奨ロードマップ（既存実装を壊さない順序）

### M0. 文書と境界の整理（行為なし・挙動変更なし）

- 要件定義 v3 の採用は完了（2026-12-02）。実装側の境界を次に切る。
- `velink-runtime` crate を追加し、`RuntimeProvider` trait を定義した（`4625424`）。
- 現在のホスト起動を `LocalNativeRuntime` として実装し、**挙動を変えずに**包んだ。
- 用語の所有者表（Tab / Workspace / Runtime / Session / Window / Stream）は
  [要件定義 v3 の第3.5節](../requirements-v3.md#35-状態の所有者) を正とする。

出口条件: `cargo test --workspace` が通り、既存の DEMO 02/03/04 相当が退行しない。

### M1. 宣言モデルと CLI（完了: `657d9b2`）

- `Application` / `Workspace` Manifest と `velink.lock` のスキーマを実装した（`crates/velink-env`）。
- `velink init / lock / apply / diff / verify / run` の最小実装に加え、
  `snapshot / rollback / export / import` も実装した（`apps/cli`、`docs/cli.md`）。
- `apply` は `LocalNativeRuntime`（browser）と `ContainerRuntime`（OCI）に落とす。
- `verify` は Manifest / Lockfile / 設定の Digest 一致を検証する。
  イメージ未固定は差分として検出する（`verify` は終了コード 1、`diff` は 0）。
- `attach` / `deploy` は未対応を明示して終了コード 2 で失敗する。
- 空ディレクトリは未作成と同等に扱い、`apply` が `lock` を無効化しないようにした。

出口条件の達成: `velink init` で作った定義から `lock` → `verify` → `apply` が通り、
`export` → 別ディレクトリ `import` → `verify` が relock なしで通ることを確認した。
改ざん検出（終了コード 1 と Digest 差分表示）も確認した。

### M2. Rootless Podman による GUI コンテナ（配線完了: `ef45272`、実機確認は残る）

- 読み取り専用 rootfs、`/workspace` / `/config` / `/cache` の分離（M1 の `ContainerRuntime`）。
- 仮想 Wayland Socket をコンテナへ渡す配線を実装。compositor の `LaunchContainer`
  IPC が `ContainerRuntime` へ流れる。渡すのは `WAYLAND_DISPLAY` と仮想ソケットの
  マウントのみで、ホストソケットは渡さない。shell は新規トップレベルを自動で
  タブ化するため、表示側の変更は不要。
- `velink run`（CLI）がマニフェストから直接コンテナを起動できる。
- 未固定イメージは起動前に拒否し、保留中の launch を残さない。
- 検証: stub コンテナ CLI による単体テストと、実 compositor バイナリを起動して
  IPC で `LaunchContainer` を送る E2E テストが通る。`velink run --detach` の
  生成コマンドライン（`--read-only`、`--network=none`、3 マウント、固定 Digest）
  を stub で確認した。
- 残り: Podman 実機での GUI アプリ起動と画面表示の確認（この環境に Podman が
  ないため未実施）。追記: Docker では CLI の一連の経路を実機確認済み
  （`VELINK_CONTAINER_BIN=docker`、固定 Digest・読み取り専用 rootfs・mount・
  Wayland Socket の受け渡し・run/logs/status/stop）。
- 追記（2026-12-03）: GUI コンテナの描画も実機確認。foot 入りのイメージを
  ローカルレジストリに固定 Digest で置き、compositor の仮想ディスプレイ上で
  起動 → 非ゼロの SHM フレームを取得 → 停止でウィンドウ消滅 → 再起動で
  同じウィンドウが戻る、まで確認した（`tests/container_gui.rs`、環境変数
  `VELINK_TEST_GUI_IMAGE` 指定時のみ実行）。この確認で、SHM バッファの
  `offset` を無視してプール先頭を読んでいた compositor の不具合を修正した。
  Compositor 起動中の `stop_all` は両ランタイムを停止する。
- 追記: 信頼済みホスト GUI（`spec.gui` / `velink launch` / palette）。compositor の
  `LaunchHost` IPC が `LocalNativeRuntime` で仮想ディスプレイ上に起動する。
  実 compositor バイナリに `LaunchHost` を送り、stub が仮想 display と IPC 由来の
  env を受け取る E2E テストが通る。空プログラムは起動前に拒否する。

出口条件: ホストにアプリを入れずに、定義から GUI アプリが 1 つ起動し、
削除 → 再作成で同じ画面状態に戻る。→ 配線は完了、実機確認が残る。
追記: `velink recreate <app>|--all` を追加（SS-07）。停止前に Manifest と Lockfile を
照合し、ずれていれば何も停止しない。ユーザーデータは保持したまま、同じ定義から
コンテナだけを作り直す。

### M3. 再現性とスナップショット（完了: `7f7d1c7`、署名検証は残る）

- イメージ Digest 固定、設定 Digest、データ層の分離（M1 で実装）。
- `velink verify` で 3 つの Digest を照合（M1 で実装、`--data` でデータ層を含む）。
- 再現性 Level 1〜5 の判定を `velink verify --levels` で出力（RP-12）。
  Level 1 はイメージ固定と Manifest 一致、Level 2 は設定 Digest とコンテナ権限、
  Level 3 はデータ Digest（`--data`）、Level 4 は別ノード再構築が必要なため
  ローカルでは `UNVERIFIED`、Level 5 は `UNSUPPORTED`。Level 1〜2 の失敗は終了コード 1。
- `velink status` にも到達レベルを表示し、`--json` に `reproducibility`
  （`achieved` と各レベルの状態・理由）を含めた（RP-12 / CL-13）。
- データ層のスナップショット / 復元（M1 で実装）。
- 構成ドリフト検出: `velink status`（`--json` 付き）を追加。
  Lockfile の Digest と現在の Manifest / 設定 / データを並べ、
  稼働中コンテナ（`velink.application` ラベルで照会）と突き合わせる。
  ワークスペース外のコンテナは stray として報告する。
  コンテナ CLI 不在・デーモン停止時は unknown と表示し、失敗にしない。

出口条件: DEMO 06 の「Digest を並べて一致を言う」は `status`（人手表示と
`--json`）で到達。イメージ署名検証（RP-09 / SE-09）は配線完了:
`spec.image.signatures` で鍵（ワークスペース内相対パス）を宣言すると
`verify` が Cosign を実行し、不在時は見逃さず失敗する。
Cosign 実機での本物の署名検証はレジストリが必要なため未実施。
残りは自動修復（RC-03 / RC-04）。
追記: `velink repair` を追加（RC-03 / RC-04）。欠けた層ディレクトリの再作成、
停止中のコンテナの起動、stray の報告・停止（`--strays`）を冪等に行う。
Manifest の変更は `--relock` を明示したときだけ採用し、ユーザーデータは変更しない。
修復できない項目は `unresolved` として終了コード 1 を返す。
追記: ライフサイクルの欠けとして `velink stop`（SS-06 の CLI 対応、CL-14）を
追加。`stop <app>` / `stop --all` で稼働コンテナを停止・削除する。
`status --json` は CL-15 として要件化した。
追記: 環境変数と秘密情報（EC-12）。`spec.env` で実行時注入を宣言し、
`value`（非秘密のみ）、`valueFrom.env`（ホスト環境変数）、
`valueFrom.file`（ワークスペース内ファイル）を使い分ける。
秘密らしい名前のインライン値は `verify` が `SecretValue` として失敗し、
Level 2 にも反映する。lockfile は変数名と出所だけを記録し、値は含まない。

### M4. Remote / exkes 統合

- VNC 経路を VDSP（Control / Video / Input / Feedback）に置き換える。
- exkes の Environment 作成 API に接続し、`velink deploy --node` を実装。
- Session 参照を保存し、切断 → 再接続 → Window/Stream 再同期を実装。
- `connection_epoch` / `focus_epoch` を導入し、古い入力を破棄。

出口条件: DEMO 03 を「別端末から同じセッションへ戻る」として実演できる。

### M5. 実用化・強化

- IME（日本語入力）。配線は完了: compositor が text-input プロトコルを提供し、
  shell が egui の IME イベント（確定・preedit）を転送する。
  合成中は物理キーの転送を止めて二重入力を防ぐ。
  実 Wayland クライアントとのプロトコルテストが通る。
  実ブラウザでの日本語入力確認はこの環境にブラウザがなく未実施。
  ファイル転送、音声、通知、GPU（DMA-BUF）と映像圧縮、Secret Store、
  環境バージョン管理は残る。
- イメージ署名、Secret Store、監査の Runtime 側への拡張。
- 環境バージョン管理（`velink rollback`）。

## 7. 決定事項と残る論点

### 決定済み（2026-12-02）

1. **v3 は v2.1 の後継。** [要件定義 v3](../requirements-v3.md) を正式版とし、v2.1 はアーカイブする。
2. **コンテナ実行基盤は Rootless Podman を第一実装。** containerd は exkes 側の Adapter とする。
3. **独自 Web Engine は P2 のまま据え置き。** v3.0 の P0 に含めない。
4. **Lapis は P2 の任意統合。** Terminal / Editor はコンテナアプリでも代替できる。

### 残る論点

1. **Shell の UI 基盤を egui のまま続けるか。**
   v3 の「GPU Compositor / Hybrid UI」を本気でやるなら、最終的には独自ウィンドウ統合が要る。
   ただし M2 までは egui で十分。
2. **初期対応アプリのセット。**
   Terminal、エディタ、ブラウザのどれを最初のコンテナ対象にするか。
   DEMO 02 を最短で成立させるなら Terminal + ブラウザ。
3. **ローカル利用時の認証要否。**
   現状のローカル Shell は無認証。Workspace 間の分離と合わせて範囲を決める。
4. **Lapis / kivra / exkes の役割分担の詳細。**
   所有者は v3 で定義したが、Protocol と連携時期は未確定。

## 8. 文書・運用の気づき

- `README.md` のショートカット表が途中の説明文で分断され、Markdown 表として壊れている。
- `docs/requirements-v2.1.md` の MVP チェックリストは「0/10」のままだったが、
  v3 で DEMO 01〜06 による評価に置き換えた。要件文書に進捗を書き込まない運用にする。
- `docs/` に v2.0 本体が無く、追記だけが存在する。v3 採用に伴い、要件と設計の参照先を整理した。
- ローカル環境に `libxkbcommon-dev` が無いとワークスペース全体のテストがリンクできない。
  CI は導入済みなので、開発者向けの前提条件を README に書くべき。

## 付録 A. 構想と実装ファイルの対応

| 構想 | 実装 |
| --- | --- |
| 統合タブ UI | `apps/shell/src/app.rs`, `crates/velink-core/src/lib.rs` |
| 仮想 Wayland | `crates/wayland-compositor/src/server.rs` |
| ウィンドウ管理 | `crates/wayland-compositor/src/windows.rs`, `lib.rs` |
| 制御 IPC | `crates/velink-ipc/src/lib.rs` |
| セッション保存 | `apps/shell/src/session.rs` |
| 監査ログ | `apps/shell/src/audit.rs` |
| Remote 表示 | `apps/desktop/src/remote_client.rs`, `crates/velink-remote/src/` |
| 認証 | `apps/desktop/src/auth.rs` |
| 配置 | `deploy/kubernetes/`, `crates/velink-remote/Dockerfile` |

## 付録 B. 状態の所有者（提案）

| リソース | 所有者 |
| --- | --- |
| Tab / Workspace / Layout | Velink Shell |
| Application / Workspace Manifest / Lockfile | Velink Core（新規） |
| Runtime の作成・停止・配置 | Runtime Provider（Local / exkes） |
| GUI Session | Runtime Agent |
| Window / Surface | 仮想 Wayland Compositor |
| 入力フォーカスと世代 | Velink Shell（Browser Core） |
| 映像 Stream | VDSP Adapter |
| ユーザーデータ | Storage Provider（新規） |

v2.1 の「二重の正規状態を作らない」原則を、Runtime と Session にも適用する。
