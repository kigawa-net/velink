# Velink 要件定義 v3

> 状態: 正式版。**v2.1 を置き換える。**
> 制定: 2026-12-02
> 置き換え対象: [要件定義 v2.1](requirements-v2.1.md)（履歴として保持）
> 関連: [v3 現状照合レポート](architecture/velink-v3-gap-analysis.md) / [アーキテクチャ v2.0 追記](architecture/velink-architecture-v2-addendum.md)
> 実装の現状: 照合レポート（`main` / `2df9d7b` 時点）を参照。本要件は「あるべき姿」を定義し、進捗は Issue を正とする。

## 1. プロジェクト定義

### 1.1 ミッション

コンピューティング環境を物理端末と OS から解放する。

### 1.2 ビジョン

あらゆる端末から、同じコンピューティング環境を利用できる世界を実現する。

**Your environment. Anywhere.**

### 1.3 コンセプト

**コンピューターを所有するのではなく、コンピューティング環境を所有する。**

端末に OS・アプリケーション・設定・データを紐づけるのではなく、ユーザー単位で独立した
コンピューティング環境として管理する。Velink はその環境の構築・操作・移行・再現を担う。

### 1.4 製品分類

| 項目 | 内容 |
| --- | --- |
| 名称 | Velink |
| リポジトリ | [kigawa-net/velink](https://github.com/kigawa-net/velink) |
| 開発言語 | Rust |
| 初期対象 OS | Linux |
| 製品分類 | 再現可能なコンピューティング環境 / 統合アプリケーションプラットフォーム |
| 主要関連システム | exkes、keruta、Klestra、Fortis、Qorynth、kivra、Nexyra |

### 1.5 スコープ

Velink は次の 4 つを統合する。

| 機能 | 内容 |
| --- | --- |
| Web Browser | 外部ブラウザと、将来の独自 Web Engine を選択して利用する |
| Application Workspace | GUI / CLI / Web アプリケーションをタブと分割画面で管理する |
| Reproducible Environment | 環境定義からアプリケーション・設定・データを再構築する |
| Remote Workspace | exkes と連携し、実行環境を端末から分離する |

### 1.6 非目標（v3.0 では要求しない）

- 独自 LLM（Nexyra）の完成
- 独自分散ストレージ（Fortis）の完成
- 独自鍵管理（Qorynth）の完成
- Windows アプリケーションの完全対応
- プロセス・メモリ状態のライブマイグレーション（Level 5）
- 独自 Web Engine による一般 Web サイトの完全表示

これらは既存技術で代替可能なインターフェースを設計し、P2 以降で段階的に実装する。

### 1.7 既存システムとの差別化

| 機能 | ブラウザ | リモートデスクトップ | コンテナ基盤 | Velink 構想 |
| --- | --- | --- | --- | --- |
| Web 閲覧 | ○ | ○ | △ | ○ |
| ネイティブ GUI | × | ○ | △ | ○ |
| アプリ単位の隔離 | △ | △ | ○ | ○ |
| 宣言的環境管理 | △ | △ | ○ | ○ |
| 環境全体の再現 | △ | △ | △ | ○ |
| 統合タブ UI | ○ | △ | × | ○ |
| ローカル・リモート統合 | △ | △ | ○ | ○ |
| セッション継承 | △ | ○ | △ | ○ |
| 分散リソース活用 | △ | △ | ○ | ○ |
| AI 統合 | △ | △ | △ | ○ |

個々の機能には既存技術が存在する。Velink の独自性は、それらをユーザー中心の
コンピューティング環境として統合する点に置く。

## 2. 設計思想

| 設計思想 | 概要 |
| --- | --- |
| User-Centric Computing | ユーザーを中心とした環境管理 |
| Location Transparency | アプリケーションの実行場所の透過性 |
| Immutable Environment | 不変な実行環境 |
| Reproducible Computing | コンピューティング環境の再現性 |
| State Continuity | 端末間での作業状態の継承 |
| Resource Federation | 複数の計算資源の統合 |
| Digital Sovereignty | ユーザー自身による環境・データの管理 |
| AI-Native | AI と実行環境の統合 |
| Declarative Management | 宣言的な環境構築・管理 |

**優先原則**: 再現性 > 利便性。環境の意図しない変更やデータ消失を防ぐことを、
新機能の追加より優先する。

## 3. アーキテクチャ

### 3.1 関連プロジェクト

| プロジェクト | 責務 | v3 での扱い |
| --- | --- | --- |
| Velink | UI・ブラウザ・環境定義・CLI | 本リポジトリ |
| exkes | コンテナ実行・セッション管理・環境再構築 | Remote Runtime の第一候補 |
| keruta | 分散リソース管理 | P2。インターフェースのみ設計 |
| Klestra | 分散インフラ・ネットワーク | P2 |
| Fortis | 分散データ管理 | P2。永続化は既存技術で代替 |
| Qorynth | 分散鍵管理・信頼基盤 | P2。Secret は既存 Store で代替 |
| kivra | 自律型 AI エージェント | P2。AI Tab の実行主体候補 |
| Nexyra | 独自 LLM・分散推論 | P2。外部 LLM で代替可能にする |
| Lapis | 開発ワークスペース（v2.1 由来） | P2。v3 の必須要件ではない |

各プロジェクトは独立性を維持し、Velink を通じて統合する。すべての自作基盤の完成を
Velink の前提条件にはしない。

### 3.2 レイヤ構成

```text
Velink Shell
  Workspace / Tab / Split View / Command Palette / Native Overlay
        │
Browser Core
  Content / Runtime / Session / Permission / Input
        │
┌──────────────────┬─────────────────────┬──────────────────────────┐
│ Velink Engine    │ External Browser    │ Native / Container App   │
│ 独自 Web Engine   │ Firefox / Chromium  │ GUI / CLI / サービス      │
└──────────────────┴─────────────────────┴──────────────────────────┘
        │
Environment Layer
  Application / Workspace Manifest / Lockfile / Snapshot
        │
Runtime Provider Interface
  Local Native / Rootless Podman / exkes (Kubernetes)
        │
Display Transport
  Local shared buffer / VDSP (remote)
        │
Storage Provider
  Workspace / Config / Cache / Secrets
```

**Content・Runtime・Surface を独立させる**ことを基本原則とする。
UI は Runtime の実装を知らず、Runtime は UI の描画方法を知らない。

### 3.3 Runtime Provider 境界

すべての実行基盤は次の共通インターフェースの背後に置く。

```text
create(ApplicationManifest, WorkspaceContext) -> RuntimeHandle
attach(RuntimeRef) / detach(RuntimeRef)
start / stop / recreate
suspend / resume（対応する場合のみ）
snapshot / restore（対応する場合のみ）
status(RuntimeRef) -> RuntimeState
```

- `LocalNativeRuntime`: ホスト上で直接実行する。信頼済みアプリ専用。
- `ContainerRuntime`: Rootless Podman による OCI コンテナ実行。
- `RemoteRuntime`: exkes / Kubernetes 上の実行環境。

未対応の操作は「非対応」を明示的に返し、成功したように見せない。

### 3.4 技術スタック

| 領域 | 採用・候補 |
| --- | --- |
| メイン言語 | Rust |
| 非同期処理 | Tokio |
| UI | egui（現行）。将来の GPU Compositor は wgpu 等を候補として検証 |
| 仮想 Wayland | Smithay |
| コンテナ | OCI、Rootless Podman（第一実装）、containerd / runc（exkes 側） |
| イメージ構築 | BuildKit（候補）、Nix（再現可能ビルドの候補） |
| ローカル IPC | Unix Domain Socket |
| リモート制御 | VDSP。Transport は QUIC / WebRTC を候補 |
| 映像 | H.264。ローカルは共有バッファ（DMA-BUF）を優先 |
| 音声 | PipeWire（ローカル）、VDSP Audio（リモート） |
| 認証 | OIDC |
| イメージ署名 | Cosign |
| Secret | OpenBao 等（候補）。初期は OS の資格情報ストアで代替 |
| オーケストレーション | Kubernetes / exkes |
| プロセス Checkpoint | CRIU（P3） |

技術選定は実機検証で確定する。複数候補を併記した項目は、Adapter で差し替え可能にする。

### 3.5 状態の所有者

| リソース | 正本の所有者 |
| --- | --- |
| Tab / Workspace Layout | Velink Shell |
| Application / Workspace Manifest / Lockfile | Velink Core |
| Runtime の作成・停止・配置 | Runtime Provider（Local / exkes） |
| GUI Session | Runtime Agent |
| Window / Surface | 仮想 Wayland Compositor |
| 入力フォーカスと世代 | Velink Shell（Browser Core） |
| 映像 Stream | VDSP Adapter |
| ユーザーデータ | Storage Provider |
| Document / Revision | 外部エディタまたは Lapis Host（採用時） |

同一リソースに二重の正規状態を作らない。接続状態と Runtime 状態を混同しない。

## 4. 機能要件

優先度: P0 必須 / P1 実用化 / P2 拡張 / P3 長期。

### 4.1 ブラウザ基本機能

| ID | 要件 | 優先度 |
| --- | --- | --- |
| BR-01 | Web ページを表示できる | P0 |
| BR-02 | URL によるナビゲーション | P0 |
| BR-03 | 戻る・進む・再読み込み | P0 |
| BR-04 | 複数タブの管理 | P0 |
| BR-05 | 閲覧履歴の管理 | P1 |
| BR-06 | ブックマーク管理 | P1 |
| BR-07 | ダウンロード管理 | P1 |
| BR-08 | ブラウザプロファイル管理 | P1 |
| BR-09 | プライベートブラウジング | P1 |
| BR-10 | セッション復元 | P1 |
| BR-11 | サイト単位の権限管理 | P1 |
| BR-12 | サイト単位のブラウザ選択 | P2 |

外部ブラウザ固有の履歴・Cookie・拡張機能は、そのブラウザ自身が管理する。

### 4.2 UI・UX

設計思想は **Content First / Chrome on Demand**。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| UI-01 | 常設ツールバーを必要としない | P0 |
| UI-02 | Command Palette | P0 |
| UI-03 | Tab Switcher | P0 |
| UI-04 | Native Overlay | P0 |
| UI-05 | Internal Web UI | P1 |
| UI-06 | キーボード中心の操作 | P0 |
| UI-07 | Split View | P0 |
| UI-08 | ドラッグによるタブ配置 | P1 |
| UI-09 | マルチウィンドウ | P1 |
| UI-10 | テーマ・ショートカット設定 | P2 |
| UI-11 | アクセシビリティ | P1 |
| UI-12 | セキュリティ情報の信頼できる表示 | P0 |
| UI-13 | Web / Native / Terminal / Workspace / AI タブの統一管理 | P0 |
| UI-14 | ポップアップ・ダイアログの親子管理 | P1 |
| UI-15 | IME / タッチ入力 | P1 |

### 4.3 Workspace

| ID | 要件 | 優先度 |
| --- | --- | --- |
| WS-01 | 複数 Workspace の作成 | P0 |
| WS-02 | Workspace 間の切り替え | P0 |
| WS-03 | タブと画面配置の保存 | P1 |
| WS-04 | Workspace ごとの Runtime 設定 | P1 |
| WS-05 | Workspace ごとのブラウザ設定 | P1 |
| WS-06 | Workspace の復元 | P0 |
| WS-07 | Workspace と環境定義の関連付け | P0 |
| WS-08 | exkes Workspace との関連付け | P1 |
| WS-09 | Workspace 間のタブ移動 | P2 |
| WS-10 | Workspace 単位のネットワーク分離 | P1 |

設定の優先順位は Tab > Site/Application > Workspace > Global とし、上位を優先する。

### 4.4 独自 Web Engine

Chromium / Firefox のフォークではなく、独立した Web Engine を長期的に開発する。
v3.0 の P0 には含めない。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| WE-01 | HTML Parser | P2 |
| WE-02 | DOM Tree | P2 |
| WE-03 | CSS Parser / CSSOM | P2 |
| WE-04 | Style Engine | P2 |
| WE-05 | Block / Inline Layout | P2 |
| WE-06 | Flexbox / Grid Layout | P2 |
| WE-07 | JavaScript 実行 | P2 |
| WE-08 | WebIDL Binding | P2 |
| WE-09 | JavaScript Event Loop | P2 |
| WE-10 | Paint / Display List 生成 | P2 |
| WE-11 | Incremental Rendering | P3 |
| WE-12 | Task Graph による並列処理 | P3 |
| WE-13 | Compositor Scrolling | P3 |
| WE-14 | Web Platform Tests 対応 | P2 |
| WE-15 | Web API の段階的実装 | P3 |
| WE-16 | Site Isolation | P2 |

### 4.5 外部ブラウザ統合

既存ブラウザを改造せず、アプリケーションとして実行する。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| EB-01 | Firefox の起動・埋め込み | P0 |
| EB-02 | Chromium の起動・埋め込み | P0 |
| EB-03 | その他ブラウザの追加 | P2 |
| EB-04 | ブラウザごとのプロファイル管理 | P1 |
| EB-05 | Window-per-Tab | P0 |
| EB-06 | 複数ブラウザの同時実行 | P0 |
| EB-07 | 外部ブラウザの Split View | P0 |
| EB-08 | 内部タブ情報の取得 | P2 |
| EB-09 | Browser Control Adapter | P2 |
| EB-10 | ブラウザイベント同期 | P2 |
| EB-11 | Kiosk / App Mode | P1 |
| EB-12 | 外部ブラウザの障害復旧 | P1 |

内部タブを独立 Surface として取得できない場合は、ウィンドウ単位で管理する。
v3 では外部ブラウザも可能な限りコンテナ Runtime 上で動かす。

### 4.6 ネイティブアプリケーション

| ID | 要件 | 優先度 |
| --- | --- | --- |
| NA-01 | GUI アプリケーションの起動 | P0 |
| NA-02 | Native Application Tab | P0 |
| NA-03 | 仮想 Wayland Compositor | P0 |
| NA-04 | 複数ウィンドウ管理 | P0 |
| NA-05 | Window 単位の画面転送 | P0 |
| NA-06 | ウィンドウサイズ変更 | P0 |
| NA-07 | Popup・Modal 管理 | P1 |
| NA-08 | キーボード・マウス入力転送 | P0 |
| NA-09 | IME 対応 | P1 |
| NA-10 | Clipboard 共有 | P1 |
| NA-11 | ファイル転送 | P1 |
| NA-12 | Drag & Drop | P2 |
| NA-13 | バックグラウンド実行 | P1 |
| NA-14 | アプリケーション起動設定 | P1 |
| NA-15 | 起動要求とウィンドウの一意な対応付け | P0 |
| NA-16 | アプリケーション単位の権限制御 | P0 |

### 4.7 コンテナ化

アプリケーションを OS から分離し、独立した OCI コンテナとして実行する。

| 種類 | 実行方式 | 優先度 |
| --- | --- | --- |
| Web アプリケーション | Browser Runtime | P0 |
| Linux GUI アプリ | OCI コンテナ | P0 |
| Linux CLI アプリ | OCI コンテナ | P1 |
| GPU アプリケーション | GPU 対応コンテナ | P1 |
| Windows アプリ | Wine / 仮想マシン | P3 |
| バックグラウンドサービス | OCI コンテナ | P2 |
| AI エージェント | 隔離された実行環境 | P2 |
| 外部ブラウザ | 独立した Browser Runtime | P0 |

```text
Application Container
├── Application Binary
├── OS Userspace
├── System Libraries
├── Application Dependencies
├── Display Interface
├── Audio Interface
├── Runtime Agent
└── Mounted Workspace
```

| ID | 要件 | 優先度 |
| --- | --- | --- |
| CT-01 | OCI イメージからアプリを実行できる | P0 |
| CT-02 | Rootless で実行できる | P0 |
| CT-03 | 読み取り専用ルートファイルシステム | P0 |
| CT-04 | Workspace / Config / Cache の分離マウント | P0 |
| CT-05 | 仮想 Wayland への接続 | P0 |
| CT-06 | 音声インターフェース（PipeWire） | P1 |
| CT-07 | GPU 対応コンテナ | P1 |
| CT-08 | Windows アプリ（Wine / VM） | P3 |
| CT-09 | バックグラウンドサービス | P2 |
| CT-10 | AI エージェント用の隔離実行環境 | P2 |
| CT-11 | イメージ Digest の固定 | P0 |
| CT-12 | コンテナの起動・終了・再作成 | P0 |
| CT-13 | CPU / メモリ / GPU のリソース制限 | P1 |
| CT-14 | コンテナ Runtime Adapter（Podman / containerd） | P0 |
| CT-15 | ホスト Wayland Socket を直接渡さない | P0 |

対応アプリケーションの範囲は段階的に広げる。Windows アプリと異種 CPU アーキテクチャは
v3.0 の対象外とする。

### 4.8 Runtime

| ID | 要件 | 優先度 |
| --- | --- | --- |
| RT-01 | Local Native 実行（信頼済みアプリのみ） | P0 |
| RT-02 | Local Container 実行 | P0 |
| RT-03 | exkes Remote 実行 | P0 |
| RT-04 | 実行先の選択・切り替え | P1 |
| RT-05 | Runtime の起動・停止 | P0 |
| RT-06 | Runtime の状態監視 | P1 |
| RT-07 | リソース使用量の制限 | P1 |
| RT-08 | 永続ストレージ | P0 |
| RT-09 | ネットワークポリシー | P1 |
| RT-10 | 接続断からの復旧 | P1 |
| RT-11 | Runtime への再接続 | P0 |
| RT-12 | 実行環境ごとの認証 | P1 |
| RT-13 | Runtime Provider 共通インターフェース | P0 |
| RT-14 | Hybrid / Distributed 配置 | P2 |

実行モード:

| モード | 概要 | 対応要件 |
| --- | --- | --- |
| Local | 操作端末上で実行 | RT-01, RT-02 |
| Remote | リモートサーバー上で実行 | RT-03 |
| Hybrid | ローカル・リモートを混在 | RT-14 |
| Distributed | 複数の実行ノードに分散配置 | RT-14, keruta 連携 |

実行先は CPU、GPU、メモリ、ネットワーク遅延、データの配置、アーキテクチャ、
セキュリティポリシーなどを基に決定する。

Runtime の切り替えは新しい環境での再起動・再接続を基本とし、実行中プロセスの
透過的なライブマイグレーションは保証しない。

### 4.9 GUI 転送（VDSP）

ローカルとリモートで共通の GUI 転送契約を使用する。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| VD-01 | Control Channel | P0 |
| VD-02 | Video Channel | P0 |
| VD-03 | Input Channel | P0 |
| VD-04 | Feedback Channel | P1 |
| VD-05 | Bulk Transfer Channel | P1 |
| VD-06 | Unix Domain Socket | P0 |
| VD-07 | QUIC + TLS | P1 |
| VD-08 | H.264 映像転送 | P0 |
| VD-09 | Multi-Surface Streaming | P0 |
| VD-10 | Adaptive Bitrate | P1 |
| VD-11 | Frame Drop 制御 | P1 |
| VD-12 | Session 再接続 | P0 |
| VD-13 | Epoch / Generation 管理 | P0 |
| VD-14 | Window 別 Resize | P0 |
| VD-15 | Zero-copy Buffer 共有 | P2 |
| VD-16 | ハードウェアエンコード | P1 |
| VD-17 | 音声転送 | P1 |
| VD-18 | Transport Adapter の差し替え | P0 |

ローカルでは可能な場合に映像のエンコード・デコードを省略し、GPU Buffer 共有による
低遅延化を行う。リモートでは映像転送にフォールバックする。

### 4.10 GPU Compositor

| ID | 要件 | 優先度 |
| --- | --- | --- |
| GP-01 | Unified Scene Graph | P0 |
| GP-02 | 複数 Surface の合成 | P0 |
| GP-03 | GPU Texture 描画 | P0 |
| GP-04 | Frame Scheduling | P0 |
| GP-05 | Surface ごとの Damage Tracking | P1 |
| GP-06 | GPU Resource Budget | P1 |
| GP-07 | 非表示 Surface の更新抑制 | P1 |
| GP-08 | Display List の検証 | P2 |
| GP-09 | GPU Process 障害復旧 | P1 |
| GP-10 | 非同期スクロール | P3 |

### 4.11 OS 機能の抽象化

| ID | 機能 | コンポーネント | 優先度 |
| --- | --- | --- | --- |
| OB-01 | GUI 描画 | Display Bridge | P0 |
| OB-02 | 入力 | Input Bridge | P0 |
| OB-03 | ファイル | Virtual Filesystem | P1 |
| OB-04 | 音声 | Audio Bridge | P1 |
| OB-05 | マイク | Virtual Microphone | P2 |
| OB-06 | カメラ | Virtual Camera | P2 |
| OB-07 | クリップボード | Clipboard Bridge | P1 |
| OB-08 | 通知 | Notification Bridge | P2 |
| OB-09 | USB | Device Broker | P3 |
| OB-10 | 認証 | Identity Broker | P1 |
| OB-11 | アプリ間通信 | Application IPC | P2 |
| OB-12 | GPU | Resource Broker | P1 |

デバイスへのアクセスはアプリケーション単位で許可・制限する。既定は拒否とする。

### 4.12 セッション管理

実行環境と表示環境のライフサイクルを分離する。

| ID | 操作 | 内容 | 優先度 |
| --- | --- | --- | --- |
| SS-01 | Create | 実行環境の構築 | P0 |
| SS-02 | Attach | セッションへ接続 | P0 |
| SS-03 | Detach | 表示接続のみ切断 | P0 |
| SS-04 | Suspend | プロセスの一時停止 | P2 |
| SS-05 | Resume | プロセスの再開 | P2 |
| SS-06 | Stop | アプリケーションの終了 | P0 |
| SS-07 | Recreate | 環境定義から再構築 | P0 |
| SS-08 | Snapshot | 復元用の状態保存 | P1 |
| SS-09 | Restore | 保存された環境・データの復元 | P1 |
| SS-10 | Migrate | 別ノードへの環境移行 | P3 |
| SS-11 | Checkpoint | プロセス状態の保存（Level 5） | P3 |
| SS-12 | 世代管理 | runtime / session / connection / display / focus epoch | P0 |

セッションの再接続、環境の再構築、プロセスの復元はそれぞれ独立した機能として設計する。
切断だけではセッション終了と判断しない。

### 4.13 Computing Environment as Code

```text
workspace/
├── workspace.yaml
├── velink.lock
├── applications/
│   ├── editor.yaml
│   ├── browser.yaml
│   ├── terminal.yaml
│   └── blender.yaml
├── configurations/
├── policies/
├── layouts/
└── snapshots/
```

| ID | 要件 | 優先度 |
| --- | --- | --- |
| EC-01 | `velink init` で環境定義を作成できる | P0 |
| EC-02 | Application Manifest を解釈できる | P0 |
| EC-03 | Workspace Manifest を解釈できる | P0 |
| EC-04 | Environment Lockfile を生成・検証できる | P0 |
| EC-05 | `velink apply` で定義から環境を構築できる | P0 |
| EC-06 | `velink diff` で差分を表示できる | P1 |
| EC-07 | `velink verify` で再現性を検証できる | P0 |
| EC-08 | `velink export` / `import` で環境を移せる | P1 |
| EC-09 | 環境構成をロールバックできる | P1 |
| EC-10 | Manifest / Lockfile のスキーマバージョンを管理する | P0 |
| EC-11 | 定義を Git で差分管理できる | P0 |
| EC-12 | 定義に秘密情報を直接書けない | P0 |

Manifest は望ましい環境を定義し、Lockfile は解決済みの環境構成を固定する。
同じ定義から互換性のある複数の実行ノードで環境を構築できるようにする。

### 4.14 再現性

**コンテナそのものではなく、コンテナを再構築するための情報を管理する。**

| 層 | 内容 |
| --- | --- |
| User Data Layer | 永続データ・ユーザーファイル・バックアップ |
| Configuration Layer | バージョン管理されたアプリケーション設定 |
| Ephemeral Layer | 破棄可能なキャッシュ・一時ファイル |
| Immutable Application Image | Digest で固定されたアプリ・OS ユーザー空間・依存関係 |

| ID | 要件 | 優先度 |
| --- | --- | --- |
| RP-01 | OCI イメージを Digest で固定する | P0 |
| RP-02 | ベースイメージと依存関係を固定する | P0 |
| RP-03 | 読み取り専用ルートファイルシステムを使う | P0 |
| RP-04 | 設定をバージョン管理された層に分離する | P0 |
| RP-05 | ユーザーデータを永続層に分離する | P0 |
| RP-06 | キャッシュを破棄可能な層に分離する | P0 |
| RP-07 | 設定・データの Digest を記録する | P0 |
| RP-08 | Content Addressable Storage を利用する | P2 |
| RP-09 | イメージ署名と整合性を検証する | P1 |
| RP-10 | スナップショット・復元を行う | P1 |
| RP-11 | 構成ドリフトを検出・修復する | P1 |
| RP-12 | 再現性レベルの検証結果を出力する | P0 |

### 4.15 Reconciliation Engine

| ID | 要件 | 優先度 |
| --- | --- | --- |
| RC-01 | 望ましい状態と現在の状態を比較できる | P0 |
| RC-02 | 再構築処理が冪等である | P0 |
| RC-03 | 構成ドリフトを検出できる | P1 |
| RC-04 | ドリフトを定義に基づいて修復できる | P1 |
| RC-05 | 再構築でユーザーデータを失わない | P0 |
| RC-06 | 再構築の世代を管理し、古い Window / Stream / Input を無効化する | P0 |
| RC-07 | 失敗を診断イベントとして報告する | P0 |

### 4.16 CLI

| ID | コマンド | 内容 | 優先度 |
| --- | --- | --- | --- |
| CL-01 | `velink init` | 環境定義の作成 | P0 |
| CL-02 | `velink lock` | 依存関係の固定 | P0 |
| CL-03 | `velink apply` | 環境の構築 | P0 |
| CL-04 | `velink diff` | 環境差分の確認 | P1 |
| CL-05 | `velink verify` | 再現性の検証 | P0 |
| CL-06 | `velink run` | アプリケーションの実行 | P0 |
| CL-07 | `velink attach` | セッションへの再接続 | P0 |
| CL-08 | `velink snapshot create` | 環境の保存 | P1 |
| CL-09 | `velink snapshot restore` | 環境の復元 | P1 |
| CL-10 | `velink deploy --node` | 別ノードへの配置 | P1 |
| CL-11 | `velink export` / `import` | 環境のエクスポート・インポート | P1 |
| CL-12 | `velink rollback` | 環境構成のロールバック | P1 |
| CL-13 | 終了コードと機械可読出力 | CI / 自動化向け | P1 |
| CL-14 | `velink stop` | アプリケーションの停止（SS-06 の CLI 対応） | P1 |
| CL-15 | `velink status` | 望ましい状態・Lockfile・稼働状態の表示 | P1 |
| CL-16 | `velink suspend` | アプリケーションの一時停止（SS-04 の CLI 対応） | P2 |
| CL-17 | `velink resume` | アプリケーションの再開（SS-05 の CLI 対応） | P2 |

### 4.17 exkes 統合

| ID | 要件 | 優先度 |
| --- | --- | --- |
| EX-01 | Execution Environment の作成 | P0 |
| EX-02 | GUI Session の作成 | P0 |
| EX-03 | Kubernetes 上の GUI 実行 | P0 |
| EX-04 | Workspace 永続化 | P0 |
| EX-05 | OIDC 認証 | P0 |
| EX-06 | 短命 Connection Grant | P1 |
| EX-07 | VDSP Remote 接続 | P0 |
| EX-08 | CPU・RAM・GPU リソース指定 | P1 |
| EX-09 | Runtime 再接続 | P0 |
| EX-10 | Runtime 再起動・再配置 | P1 |
| EX-11 | 開発ワークスペースの配置 | P1 |
| EX-12 | 開発サービスへの認可付き接続 | P1 |
| EX-13 | 別ノードでの環境再構築 | P0 |
| EX-14 | ノード障害時の自動再構築 | P2 |

### 4.18 Lapis 統合（任意）

v2.1 由来の要件。v3 では必須としない。Terminal / Editor はコンテナアプリでも代替できる。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| LP-01 | Lapis Host への認証付き接続 | P2 |
| LP-02 | Lapis Protocol Adapter | P2 |
| LP-03 | Workspace 参照の関連付け | P2 |
| LP-04 | Document 参照・操作 | P2 |
| LP-05 | Terminal Session への Attach | P2 |
| LP-06 | Git / Worktree 連携 | P2 |
| LP-07 | Task / Agent 連携 | P2 |
| LP-08 | Lapis Desktop の埋め込み | P2 |
| LP-09 | Development Preview | P2 |
| LP-10 | 認可付き Port Forward | P2 |
| LP-11 | Lapis から Velink の操作 | P2 |
| LP-12 | Velink から Lapis の操作 | P2 |
| LP-13 | exkes 上の Lapis Host への接続 | P2 |
| LP-14 | 接続断後の状態再同期 | P2 |
| LP-15 | GPUI 直接統合の実現性検証 | P3 |

### 4.19 AI 統合

| ID | 要件 | 優先度 |
| --- | --- | --- |
| AI-01 | AI Tab で対話できる | P2 |
| AI-02 | AI エージェントを隔離環境で実行できる | P2 |
| AI-03 | エージェントに環境操作の権限を付与できる | P2 |
| AI-04 | 操作履歴を監査できる | P2 |
| AI-05 | 外部 LLM と kivra / Nexyra を差し替えられる | P2 |
| AI-06 | エージェントの実行を中断・破棄できる | P2 |

### 4.20 セキュリティ

| ID | 領域 | 要件 | 優先度 |
| --- | --- | --- | --- |
| SE-01 | 隔離 | Rootless・Namespace・Seccomp | P0 |
| SE-02 | 隔離 | MicroVM 実行オプション | P2 |
| SE-03 | ファイル | ホストへの直接アクセスを既定で拒否 | P0 |
| SE-04 | ネットワーク | アプリケーション単位のポリシー | P1 |
| SE-05 | デバイス | 明示的なアクセス許可 | P1 |
| SE-06 | 認証 | 統合 ID・セッション認証 | P1 |
| SE-07 | 認可 | 最小権限・リソース単位の制御 | P1 |
| SE-08 | 機密情報 | Secret Store による管理 | P1 |
| SE-09 | イメージ | Digest 固定・署名検証 | P1 |
| SE-10 | 通信 | 暗号化・相互認証 | P1 |
| SE-11 | 監査 | 操作ログ・環境変更履歴 | P1 |
| SE-12 | IPC | Versioned IPC と入力検証 | P0 |
| SE-13 | Wayland | ホスト Socket の直接共有禁止 | P0 |
| SE-14 | Profile | Profile・Cookie の隔離 | P1 |
| SE-15 | Overlay | Native Security Overlay の保護 | P0 |
| SE-16 | Browser | Browser Control API の認可 | P1 |
| SE-17 | UI | Internal Web UI の権限分離 | P1 |
| SE-18 | Workspace | Workspace 間のアクセス制御 | P1 |
| SE-19 | 資源 | リソース枯渇攻撃への対策 | P1 |
| SE-20 | 認証情報 | 短命認証情報の利用 | P1 |

Local Native Runtime は強いサンドボックスを保証しない。非信頼アプリケーションには
Container または Remote Runtime を必須とする。コンテナ間でホストカーネルを共有する
リスクも考慮し、必要に応じて MicroVM を選択できるようにする。

## 5. 再現性の保証範囲

| レベル | 内容 | v3 の目標 |
| --- | --- | --- |
| Level 1 | アプリケーション・依存関係 | 必須 |
| Level 2 | 設定・権限・実行環境 | 必須 |
| Level 3 | ユーザーデータ | 必須 |
| Level 4 | ワークスペース全体 | 必須 |
| Level 5 | プロセス・メモリ状態 | 拡張（P3） |

初期実装では互換性のある Linux 実行ノード間で **Level 4** までを保証する。
Level 4 の検証は、別ノードで同じ Digest の環境を再構築し、アプリケーション・設定・
ユーザーデータ・画面構成が一致することで判定する。

## 6. 宣言モデル

### 6.1 Application Manifest

```yaml
apiVersion: velink.io/v1alpha1
kind: Application
metadata:
  name: editor
spec:
  image:
    repository: registry.example.com/editor
    digest: sha256:<digest>
  platform:
    os: linux
    architecture: amd64
  runtime:
    placement: auto
    readOnlyRootFilesystem: true
  resources:
    cpu: "2"
    memory: 4Gi
  display:
    protocol: wayland
    mode: window
  storage:
    - name: workspace
      mountPath: /workspace
      type: persistent
    - name: config
      mountPath: /config
      type: versioned
    - name: cache
      mountPath: /cache
      type: ephemeral
  permissions:
    network: restricted
    clipboard: ask
    microphone: deny
    camera: deny
    hostFilesystem: deny
  session:
    persistent: true
    detachOnClose: true
  recovery:
    strategy: recreate
```

### 6.2 Workspace Manifest

```yaml
apiVersion: velink.io/v1alpha1
kind: Workspace
metadata:
  name: development
spec:
  applications:
    - ref: applications/editor.yaml
    - ref: applications/browser.yaml
    - ref: applications/terminal.yaml
  runtime:
    placement: auto
  network:
    isolation: workspace
  volumes:
    - name: workspace
      persistent: true
  layout:
    tabs:
      - application: editor
      - application: browser
      - application: terminal
```

### 6.3 Environment Lockfile

```yaml
version: 1
applications:
  editor:
    manifestDigest: sha256:<digest>
    imageDigest: sha256:<digest>
    configDigest: sha256:<digest>
runtime:
  platform: linux/amd64
  runtimeApi: "1"
```

- Manifest は望ましい環境を定義する。
- Lockfile は解決済みの環境構成を固定する。
- Lockfile に秘密情報を含めない。
- スキーマはバージョンを持ち、後方互換性を明示する。

## 7. 非機能要件

| ID | 分類 | 要件 |
| --- | --- | --- |
| NF-01 | 性能 | Web 描画 60 FPS（通常表示時） |
| NF-02 | 性能 | GUI 転送 30–60 FPS（負荷・帯域に応じて調整） |
| NF-03 | 性能 | Local GUI 入力遅延 30 ms 以下 |
| NF-04 | 性能 | UI Frame Budget 16.7 ms（60 FPS 基準） |
| NF-05 | 性能 | UI スレッド上で Blocking I/O を実行しない |
| NF-06 | 可用性 | Renderer / アプリ障害で Shell 全体が終了しない |
| NF-07 | 可用性 | 接続断で実行プロセスを終了しない |
| NF-08 | 保守性 | Rust Workspace によるモジュール分離 |
| NF-09 | 保守性 | Protocol と Manifest のバージョンを管理する |
| NF-10 | 拡張性 | Browser / Runtime / Transport Adapter を追加できる |
| NF-11 | 移植性 | Linux を優先し、OS 依存処理を分離する |
| NF-12 | テスト | Unit / Integration / E2E を CI で実行する |
| NF-13 | テスト | 再現性テスト（Digest 照合・別ノード再構築）を持つ |
| NF-14 | 監視 | CPU / RAM / GPU / FPS / RTT / 帯域を計測できる |
| NF-15 | データ保護 | 未保存 Document や Workspace を無断で破棄しない |
| NF-16 | 文書 | 要件・設計・実装の対応を追跡できる |

性能目標は実機検証前の暫定値であり、測定環境と負荷条件を実装時に定義する。

## 8. ロードマップ

v2.1 の Browser Shell MVP は **Phase 0（完了済みの基盤）** として v3 に取り込む。
以降の Phase は v3 構想の 5 段階に対応する。

### Phase 0 — 統合 Shell（基盤・完了済み）

- タブ、Workspace、Split View、Command Palette
- 仮想 Wayland Compositor、ウィンドウ描画、入力転送
- 外部ブラウザの起動・表示・終了
- Native Overlay、セッション保存、監査ログ

### Phase 1 — 基礎実装

| 項目 | 対応要件 |
| --- | --- |
| Native Application Tab | NA-01, NA-02, NA-15 |
| Wayland GUI コンテナ | CT-01, CT-02, CT-05, CT-14, CT-15 |
| ウィンドウ描画 | NA-03, NA-05, GP-02 |
| キーボード・マウス入力転送 | NA-08, OB-02 |
| コンテナの起動・終了 | CT-12, RT-05, SS-01, SS-06 |

**完了条件**: ホストにアプリを入れず、アプリ定義から GUI コンテナを 1 つ起動し、
Velink のタブで表示・操作でき、停止・再作成できる。

### Phase 2 — 再現性

| 項目 | 対応要件 |
| --- | --- |
| Application Manifest | EC-02, EC-10 |
| Workspace Manifest | EC-03, WS-07 |
| Environment Lockfile | EC-04, RP-01, RP-07 |
| 不変コンテナ | CT-03, CT-11, RP-02, RP-03 |
| 設定・データの分離 | CT-04, RP-04, RP-05, RP-06 |
| 再構築・整合性検証 | RC-01, RC-02, RC-05, RP-12, EC-05, EC-07 |

**完了条件**: 同じ Lockfile から別の互換ノードで環境を再構築し、
イメージ・設定・データの Digest が一致する。

### Phase 3 — リモート実行

| 項目 | 対応要件 |
| --- | --- |
| exkes 統合 | EX-01, EX-02, EX-03, EX-13 |
| 映像・音声転送 | VD-02, VD-08, VD-17 |
| セッション再接続 | SS-02, SS-03, SS-12, VD-12 |
| ローカル・リモート統合 | RT-03, RT-11, VD-18 |
| 実行先の選択 | RT-04, EX-08 |

**完了条件**: ローカルで作った環境を exkes 上に配置し、別端末から同じセッションへ
再接続できる。切断してもプロセスは継続する。

### Phase 4 — 実用化

| 項目 | 対応要件 |
| --- | --- |
| 永続ストレージ | RT-08, RP-05, EX-04 |
| GPU 対応 | CT-07, GP-03, GP-06 |
| クリップボード・ファイル連携 | OB-03, OB-07, NA-10, NA-11 |
| 認証・認可 | SE-06, SE-07, SE-08, EX-05, EX-06 |
| スナップショット・復元 | SS-08, SS-09, RP-10 |
| 環境バージョン管理 | EC-06, EC-08, EC-09, CL-12 |

### Phase 5 — 次世代機能

| 項目 | 対応要件 |
| --- | --- |
| 分散リソース管理 | RT-14, keruta 連携 |
| AI エージェント統合 | AI-01〜AI-06 |
| 障害時の自動再構築 | EX-14, RC-03, RC-04 |
| 分散ストレージ・鍵管理 | RP-08, Fortis / Qorynth 連携 |
| 再現可能ビルド | Nix / BuildKit の採用検証 |
| プロセス状態の移行 | SS-10, SS-11, CRIU |

## 9. 完成基準

### 9.1 v3.0（卒業要件）

次のデモを再現できること。

| DEMO | 内容 | 対応要件 |
| --- | --- | --- |
| 01 環境構築 | 何もインストールされていない実行ノードに、環境定義から開発環境を構築する | EC-05, CT-01, CT-12 |
| 02 統合操作 | Web ブラウザ、IDE、ターミナル、GUI アプリを Velink 上で操作する | UI-13, NA-02, CT-01, BR-01 |
| 03 端末切り替え | 操作中の PC の電源を切り、別の端末から同じセッションへ接続する | SS-02, SS-03, SS-12, EX-09 |
| 04 実行環境の破棄 | 実行中のコンテナを停止・削除する | SS-06, CT-12 |
| 05 環境の完全再構築 | 別ノードで同じアプリ、設定、ユーザーデータ、画面構成を復元する | EC-05, RP-01〜07, SS-07, EX-13 |
| 06 再現性の証明 | イメージ Digest、設定 Digest、データの整合性を検証する | EC-07, RP-07, RP-12 |

### 9.2 成果物

ソースコードだけでなく、次を整備する。

- 実際に利用できるプロダクト
- インストーラー
- 技術仕様書
- アーキテクチャ設計書
- 再現性テスト
- パフォーマンス測定
- デモ映像
- 公式サイト

## 10. 優先度

| 機能 | 優先度 | 対応要件 |
| --- | --- | --- |
| Web・デスクトップアプリの統合 | P0 | UI-13, NA-02, EB-01, EB-02 |
| GUI アプリケーションのコンテナ化 | P0 | CT-01〜CT-05, CT-11, CT-12 |
| 宣言的な環境定義 | P0 | EC-01〜EC-05, EC-10, EC-11 |
| コンテナの再現性 | P0 | RP-01〜RP-07, RP-12 |
| リモート実行 | P0 | RT-03, EX-01〜EX-03, VD-02 |
| セッション継承 | P0 | SS-01〜SS-03, SS-07, SS-12 |
| 別ノードでの環境再構築 | P0 | EX-13, RC-01, RC-02 |
| GPU アクセラレーション | P1 | CT-07, GP-03, GP-06 |
| 環境バージョン管理 | P1 | EC-06, EC-08, EC-09 |
| スナップショット・復元 | P1 | SS-08, SS-09 |
| AI 統合 | P2 | AI-01〜AI-06 |
| 完全分散インフラ | P2 | RT-14 |
| ライブマイグレーション | P3 | SS-10, SS-11 |
| Windows アプリケーション対応 | P3 | CT-08 |

## 11. v2.1 からの移行

### 11.1 要件 ID の対応

| v2.1 | v3 |
| --- | --- |
| 1 プロジェクト概要 | 1 |
| 2 全体システム構成 | 3 |
| 3.1 ブラウザ基本機能 | 4.1（BR を継承） |
| 3.2 UI・UX | 4.2（UI-13〜15 を追加） |
| 3.3 Workspace | 4.3（WS-07, WS-10 を追加） |
| 3.4 独自 Web Engine | 4.4（P2 のまま） |
| 3.5 外部ブラウザ統合 | 4.5 |
| 3.6 ネイティブアプリケーション | 4.6（NA-15, NA-16 を追加） |
| 4.1 Runtime | 4.8（RT-13, RT-14 を追加） |
| 4.2 設定の優先順位 | 4.3 に統合 |
| 5 GUI 転送（VDSP） | 4.9（VD-18 を追加） |
| 6 GPU Compositor | 4.10 |
| 7 Lapis 統合 | 4.18（P2 に降格） |
| 8 exkes 統合 | 4.17（EX-13, EX-14 を追加） |
| 9 セキュリティ | 4.20（番号を振り直し） |
| 10 非機能要件 | 7 |
| 11 技術スタック | 3.4 |
| 12 開発ロードマップ | 8 |
| 13 MVP 完成条件 | 9 に置き換え |
| 14 GitHub Issue 管理 | 変更なし（Issue は継続） |
| 15 未確定事項 | 12 |
| 16 最終的な製品像 | 1 |

### 11.2 v3 で確定した決定

| 論点 | 決定 |
| --- | --- |
| 文書の位置づけ | v3 が v2.1 を置き換える。v2.1 は履歴として保持 |
| 最初のコンテナ Runtime | Rootless Podman。containerd は exkes 側の Adapter |
| 表示転送 | VDSP の論理契約を維持し、Transport を差し替え可能にする |
| 独自 Web Engine | P2 のまま。v3.0 の P0 に含めない |
| Lapis | P2 の任意統合。Terminal / Editor はコンテナアプリでも可 |
| Local Native | 信頼済みアプリ限定。非信頼アプリは Container / Remote 必須 |
| 実行基盤の境界 | `RuntimeProvider` インターフェースを必須とする |
| MVP の評価 | v2.1 の 0/10 チェックリストを廃止し、DEMO 01〜06 で評価する |

### 11.3 継続する設計文書

[アーキテクチャ v2.0 追記](architecture/velink-architecture-v2-addendum.md) のうち、
External Browser MVP、Window Binding、Input / Focus の世代規則、Session 状態モデルは
v3 でも有効とする。v3 と矛盾する記述があれば v3 を優先する。

## 12. 未確定事項

| 項目 | 課題 |
| --- | --- |
| コンテナ Runtime | Podman の rootless 動作を実機で検証する |
| Wayland in container | 仮想 Compositor とコンテナの Socket 受け渡し方式 |
| GPU | DMA-BUF の対応範囲と wgpu / Vulkan の選定 |
| 映像転送 | H.264 と WebRTC / QUIC の組み合わせ |
| 永続化 | Workspace / Config / Data の保存形式とバックアップ方式 |
| 認証 | ローカル利用時の認証要否と OIDC の適用範囲 |
| Lapis | kivra との役割分担、Protocol の公開範囲 |
| AI | エージェント権限の粒度と監査方法 |
| 性能 | ベンチマーク環境と合格基準 |
| ライセンス | 依存ライブラリと同梱イメージの利用条件 |
| Windows / macOS | 移植方式と対応時期 |

## 13. 変更履歴

| 日付 | 版 | 内容 |
| --- | --- | --- |
| 2026-11-26 | v2.1 | Browser Shell / External Browser MVP を中心とした要件 |
| 2026-12-02 | v3 | v2.1 を置き換え。コンテナ化・宣言的環境・再現性・セッション継続を中核に再定義 |

## 14. 関連リンク

- [GitHub Issues](https://github.com/kigawa-net/velink/issues)
- [v3 現状照合レポート](architecture/velink-v3-gap-analysis.md)
- [アーキテクチャ v2.0 追記](architecture/velink-architecture-v2-addendum.md)
- [Remote Desktop 実装](remote-desktop.md)
