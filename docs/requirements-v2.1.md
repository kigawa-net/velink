# Velink 要件定義 v2.1

> **アーカイブ**: この版は [Velink 要件定義 v3](requirements-v3.md) に置き換えられました。
> 履歴と v3 への移行対応のために保持しています。新規の設計・実装では v3 を参照してください。

> 状態: 暫定版。優先度、性能目標、開発フェーズは実機検証前の暫定値。
> 関連: [Velink 全体アーキテクチャ設計 v2.0 追記](architecture/velink-architecture-v2-addendum.md)
> 現状照合: [Velink 全体構想（v3）現状照合レポート](architecture/velink-v3-gap-analysis.md)

## 1. プロジェクト概要

| 項目 | 内容 |
| --- | --- |
| 名称 | Velink |
| リポジトリ | [kigawa-net/velink](https://github.com/kigawa-net/velink) |
| 開発言語 | Rust |
| 初期対象OS | Linux |
| 製品分類 | ブラウザ・統合アプリケーションプラットフォーム |
| 関連システム | Lapis、exkes |

### 目的

Webページ、既存ブラウザ、ネイティブアプリケーション、開発環境を単一のインターフェースに統合する。

コンテンツの種類や実行環境に依存せず、ユーザーが自由にアプリケーションを配置・操作できる環境を提供する。

### 基本コンセプト

- 独自Web Engineを開発する。
- FirefoxやChromiumなどの既存ブラウザをそのまま埋め込む。
- ネイティブアプリケーションをブラウザのタブとして扱う。
- ローカル・コンテナ・リモートの実行環境を切り替えられる。
- 常設UIを最小限にする。
- Lapisと連携して開発環境を統合する。
- exkesと連携してリモート実行環境を提供する。

## 2. 全体システム構成

```text
Velink Shell
  Workspace / Tab / Split View / Command Palette

Browser Core
  Content / Runtime / Session / Permission / Input

┌──────────────────┬─────────────────────┬──────────────────────────┐
│ Velink Engine    │ External Browser    │ Native Application       │
│ 独自Web Engine    │ Firefox / Chromium  │ GUIアプリケーション       │
└──────────────────┴─────────────────────┴──────────────────────────┘

Lapis
  Editor / Terminal / Agent

Unified GPU Compositor
  Display List / Texture / VDSP / Native Overlay

Execution Runtime
  Local      : Native Process
  Container  : Rootless Podman
  Remote     : exkes / Kubernetes
```

**Content・Runtime・Surfaceの3つを独立させることを、アーキテクチャの基本原則とする。**

## 3. 機能要件

優先度は以下のように分類する。

| 優先度 | 定義 |
| --- | --- |
| P0 | 基盤・初期MVPに必須 |
| P1 | 実用化に必要 |
| P2 | 拡張機能 |
| P3 | 長期開発目標 |

### 3.1 ブラウザ基本機能

| ID | 要件 | 優先度 |
| --- | --- | --- |
| BR-01 | Webページを表示できる | P0 |
| BR-02 | URLによるナビゲーション | P0 |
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

外部ブラウザ固有の履歴・Cookie・拡張機能については、そのブラウザ自身が管理することを基本とする。

### 3.2 UI・UX

設計思想は **Content First / Chrome on Demand** とする。

```text
通常表示:
  Web Content（常設のアドレスバー・タブバーなし）

操作時:
  URLまたはコマンドを入力...
  Esc
  Open URL
  Switch Workspace
  Change Runtime
  Open Lapis

  必要なときだけ操作UIを表示
```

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

### 3.3 Workspace

Workspaceは複数のコンテンツと実行環境をまとめる論理的な作業領域とする。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| WS-01 | 複数Workspaceの作成 | P0 |
| WS-02 | Workspace間の切り替え | P0 |
| WS-03 | タブと画面配置の保存 | P1 |
| WS-04 | WorkspaceごとのRuntime設定 | P1 |
| WS-05 | Workspaceごとのブラウザ設定 | P1 |
| WS-06 | Workspaceの復元 | P1 |
| WS-07 | Lapis Workspaceとの関連付け | P1 |
| WS-08 | exkes Workspaceとの関連付け | P1 |
| WS-09 | Workspace間のタブ移動 | P2 |

開発Workspaceの構成例:

- Lapis Editor
- Firefox Preview
- Terminal
- AI Agent

### 3.4 独自Web Engine

ChromiumやFirefoxのフォークではなく、独立したWeb Engineを開発する。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| WE-01 | HTML Parser | P2 |
| WE-02 | DOM Tree | P2 |
| WE-03 | CSS Parser / CSSOM | P2 |
| WE-04 | Style Engine | P2 |
| WE-05 | Block / Inline Layout | P2 |
| WE-06 | Flexbox / Grid Layout | P2 |
| WE-07 | SpiderMonkeyによるJavaScript実行 | P2 |
| WE-08 | WebIDL Binding | P2 |
| WE-09 | JavaScript Event Loop | P2 |
| WE-10 | Paint / Display List生成 | P2 |
| WE-11 | Incremental Rendering | P3 |
| WE-12 | Task Graphによる並列処理 | P3 |
| WE-13 | Compositor Scrolling | P3 |
| WE-14 | Web Platform Tests対応 | P2 |
| WE-15 | Web APIの段階的実装 | P3 |
| WE-16 | Site Isolation | P2 |

#### レンダリングパイプライン

```text
HTML / CSS / JavaScript
  → DOM / CSSOM
  → Immutable Snapshot
  → Style Engine
  → Formatting Tree
  → Layout Engine
  → Fragment Tree
  → Paint / Display List
  → GPU Compositor
```

DOMの変更順序を保証しながら、Style・Layout・Paintを依存関係に基づいて並列化する。

### 3.5 外部ブラウザ統合

既存ブラウザを改造せず、アプリケーションとして実行する。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| EB-01 | Firefoxの起動・埋め込み | P0 |
| EB-02 | Chromiumの起動・埋め込み | P0 |
| EB-03 | その他ブラウザの追加 | P2 |
| EB-04 | ブラウザごとのプロファイル管理 | P1 |
| EB-05 | Window-per-Tab | P0 |
| EB-06 | 複数ブラウザの同時実行 | P0 |
| EB-07 | 外部ブラウザのSplit View | P0 |
| EB-08 | 内部タブ情報の取得 | P2 |
| EB-09 | Browser Control Adapter | P2 |
| EB-10 | ブラウザイベント同期 | P2 |
| EB-11 | Kiosk / App Mode | P1 |
| EB-12 | 外部ブラウザの障害復旧 | P1 |

外部ブラウザの内部タブを独立したSurfaceとして取得できない場合は、ウィンドウ単位で管理する。

### 3.6 ネイティブアプリケーション

| ID | 要件 | 優先度 |
| --- | --- | --- |
| NA-01 | GUIアプリケーションの起動 | P0 |
| NA-02 | Native Application Tab | P0 |
| NA-03 | 仮想Wayland Compositor | P0 |
| NA-04 | 複数ウィンドウ管理 | P0 |
| NA-05 | Window単位の画面転送 | P0 |
| NA-06 | ウィンドウサイズ変更 | P0 |
| NA-07 | Popup・Modal管理 | P1 |
| NA-08 | キーボード・マウス入力転送 | P0 |
| NA-09 | IME対応 | P1 |
| NA-10 | Clipboard共有 | P1 |
| NA-11 | ファイル転送 | P1 |
| NA-12 | Drag & Drop | P2 |
| NA-13 | バックグラウンド実行 | P1 |
| NA-14 | アプリケーション起動設定 | P1 |

## 4. 実行環境要件

### 4.1 Runtime

| Runtime | 内容 |
| --- | --- |
| Local Native | ホストOS上で直接実行 |
| Local Container | Rootless Podmanで隔離実行 |
| Remote Runtime | exkesを利用したリモート実行 |

| ID | 要件 | 優先度 |
| --- | --- | --- |
| RT-01 | Local Native実行 | P0 |
| RT-02 | Rootless Container実行 | P1 |
| RT-03 | exkes Remote実行 | P1 |
| RT-04 | Runtimeの選択・切り替え | P1 |
| RT-05 | Runtimeの起動・停止 | P0 |
| RT-06 | Runtimeの状態監視 | P1 |
| RT-07 | リソース使用量の制限 | P1 |
| RT-08 | 永続ストレージ | P1 |
| RT-09 | ネットワークポリシー | P1 |
| RT-10 | 接続断からの復旧 | P1 |
| RT-11 | Runtimeへの再接続 | P1 |
| RT-12 | 実行環境ごとの認証 | P1 |

### 4.2 設定の優先順位

| 階層 | 内容 |
| --- | --- |
| Tab | 個別タブの設定 |
| Site / Application | サイト・アプリケーション単位 |
| Workspace | 作業領域の既定設定 |
| Global | Velink全体の既定設定 |

上位の設定を優先する。

Runtimeの切り替えは新しい環境での再起動・再接続を基本とし、実行中プロセスの透過的なライブマイグレーションは保証しない。

## 5. GUI転送要件

### VDSP — Virtual Display Streaming Protocol

ローカルとリモートで共通のGUI転送契約を使用する。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| VD-01 | Control Channel | P0 |
| VD-02 | Video Channel | P0 |
| VD-03 | Input Channel | P0 |
| VD-04 | Feedback Channel | P1 |
| VD-05 | Bulk Transfer Channel | P1 |
| VD-06 | Unix Domain Socket | P0 |
| VD-07 | QUIC + TLS | P1 |
| VD-08 | H.264映像転送 | P0 |
| VD-09 | Multi-Surface Streaming | P0 |
| VD-10 | Adaptive Bitrate | P1 |
| VD-11 | Frame Drop制御 | P1 |
| VD-12 | Session再接続 | P1 |
| VD-13 | Epoch / Generation管理 | P0 |
| VD-14 | Window別Resize | P0 |
| VD-15 | Zero-copy Buffer共有 | P2 |
| VD-16 | ハードウェアエンコード | P1 |
| VD-17 | 音声転送 | P2 |

ローカル環境では、可能な場合に映像のエンコード・デコードを省略し、GPU Buffer共有による低遅延化を行う。

## 6. GPU Compositor要件

すべてのコンテンツを共通Scene Graphで描画する。

```text
Web Display List
External Browser Texture
Native App Texture
Internal Web UI
        │
        ▼
GPU Scene Graph
  Transform / Clip / Effect / Scroll / Damage
        │
        ▼
Native Security Overlay
        │
        ▼
Window Surface
```

| ID | 要件 | 優先度 |
| --- | --- | --- |
| GP-01 | Unified Scene Graph | P0 |
| GP-02 | 複数Surfaceの合成 | P0 |
| GP-03 | GPU Texture描画 | P0 |
| GP-04 | Frame Scheduling | P0 |
| GP-05 | SurfaceごとのDamage Tracking | P1 |
| GP-06 | GPU Resource Budget | P1 |
| GP-07 | 非表示Surfaceの更新抑制 | P1 |
| GP-08 | Display Listの検証 | P2 |
| GP-09 | GPU Process障害復旧 | P1 |
| GP-10 | 非同期スクロール | P3 |

## 7. Lapis統合要件

[yuki-net/lapis](https://github.com/yuki-net/lapis) を開発ワークスペース基盤として利用する。

Lapisの機能をVelinkで再実装するのではなく、GUI埋め込みとProtocol連携を組み合わせる。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| LP-01 | Lapis Hostへの認証付き接続 | P1 |
| LP-02 | Lapis Protocol Adapter | P1 |
| LP-03 | Workspace参照の関連付け | P1 |
| LP-04 | Document参照・操作 | P1 |
| LP-05 | Terminal SessionへのAttach | P1 |
| LP-06 | Git / Worktree連携 | P2 |
| LP-07 | Task / Agent連携 | P1 |
| LP-08 | Lapis Desktopの埋め込み | P1 |
| LP-09 | Development Preview | P1 |
| LP-10 | 認可付きPort Forward | P1 |
| LP-11 | LapisからVelinkの操作 | P2 |
| LP-12 | VelinkからLapisの操作 | P2 |
| LP-13 | exkes上のLapis Hostへの接続 | P1 |
| LP-14 | 接続断後の状態再同期 | P1 |
| LP-15 | GPUI直接統合の実現性検証 | P3 |

### 状態の所有権

| リソース | 正本の所有者 |
| --- | --- |
| Velink Tab | Velink |
| Velink Workspace Layout | Velink |
| Lapis Panel / Editor表示状態 | Lapis Desktop |
| Document / Revision | Lapis Host |
| Terminal Process | Lapis Host |
| Git / Worktree | Lapis Host |
| Task / Agent実行状態 | Lapis Host |
| Remote Execution Environment | exkes |
| GUI Window / Surface | Virtual Wayland Compositor |
| GUI Session | 対応するRuntime Agent |

Lapis HostとVelinkの間に二重の正規状態を作らない。

### 関連Issue

[#27](https://github.com/kigawa-net/velink/issues/27)・[#28](https://github.com/kigawa-net/velink/issues/28)・[#29](https://github.com/kigawa-net/velink/issues/29)・[#30](https://github.com/kigawa-net/velink/issues/30)・[#31](https://github.com/kigawa-net/velink/issues/31)・[#32](https://github.com/kigawa-net/velink/issues/32)

## 8. exkes統合要件

[kigawa-net/exkes](https://github.com/kigawa-net/exkes) をリモート実行基盤として利用する。

| ID | 要件 | 優先度 |
| --- | --- | --- |
| EX-01 | Execution Environmentの作成 | P1 |
| EX-02 | GUI Sessionの作成 | P1 |
| EX-03 | Kubernetes上のGUI実行 | P1 |
| EX-04 | Workspace永続化 | P1 |
| EX-05 | OIDC認証 | P1 |
| EX-06 | 短命Connection Grant | P1 |
| EX-07 | VDSP Remote接続 | P1 |
| EX-08 | CPU・RAM・GPUリソース指定 | P1 |
| EX-09 | Runtime再接続 | P1 |
| EX-10 | Runtime再起動・再配置 | P2 |
| EX-11 | Lapis Hostの配置 | P1 |
| EX-12 | 開発サービスへの認可付き接続 | P1 |

## 9. セキュリティ要件

| ID | 要件 | 優先度 |
| --- | --- | --- |
| SE-01 | Browser ProcessとRendererの分離 | P0 |
| SE-02 | GPU Processの分離 | P0 |
| SE-03 | Versioned IPCと入力検証 | P0 |
| SE-04 | Permission Broker | P0 |
| SE-05 | ホストWayland Socketの直接共有禁止 | P0 |
| SE-06 | ファイルアクセス制御 | P0 |
| SE-07 | Clipboardアクセス制御 | P1 |
| SE-08 | Runtimeごとのネットワーク制御 | P1 |
| SE-09 | Profile・Cookieの隔離 | P1 |
| SE-10 | Remote通信の暗号化 | P1 |
| SE-11 | 短命認証情報の利用 | P1 |
| SE-12 | Credentialの安全な保管 | P1 |
| SE-13 | Native Security Overlayの保護 | P0 |
| SE-14 | Browser Control APIの認可 | P1 |
| SE-15 | Internal Web UIの権限分離 | P1 |
| SE-16 | Workspace間のアクセス制御 | P1 |
| SE-17 | 監査ログ | P1 |
| SE-18 | リソース枯渇攻撃への対策 | P1 |

Local Native Runtimeは強いサンドボックスを保証しない。非信頼アプリケーションにはContainerまたは適切に隔離されたRemote Runtimeを使用する。

また、Remote Runtimeの管理者から実行中のデータを保護する機能は、通常のコンテナ隔離だけでは保証できない。

## 10. 非機能要件

以下は現時点での暫定的な性能目標とする。測定環境や負荷条件は実装時に定義する。

| 指標 | 目標 |
| --- | --- |
| Web描画 | 60 FPS（通常表示時） |
| GUI転送 | 30–60 FPS（負荷・帯域に応じて調整） |
| Local GUI入力遅延 | 30 ms以下（入力から画面反映まで） |
| UI Frame Budget | 16.7 ms（60 FPS基準） |

| 分類 | 要件 |
| --- | --- |
| 性能 | UIスレッド上でBlocking I/Oを実行しない |
| 性能 | 独立処理をTask Graphで並列化できる |
| 性能 | 非表示タブの描画負荷を削減する |
| 可用性 | Renderer障害でブラウザ全体が終了しない |
| 可用性 | Remote接続断で実行プロセスを終了しない |
| 可用性 | GPU障害から可能な範囲で復旧する |
| 保守性 | Rust Workspaceによるモジュール分離 |
| 保守性 | ProtocolのVersion管理 |
| 拡張性 | Browser・Runtime・Transport Adapterの追加 |
| 移植性 | Linuxを優先し、OS依存処理を分離 |
| テスト | Unit / Integration / E2E / WPT |
| 監視 | CPU・RAM・GPU・FPS・RTT・帯域の計測 |
| データ保護 | 未保存DocumentやWorkspaceを無断で破棄しない |

## 11. 技術スタック

| 領域 | 採用・検討技術 |
| --- | --- |
| メイン言語 | Rust |
| 非同期処理 | Tokio |
| JavaScript Engine | SpiderMonkey |
| 仮想Wayland | Smithay |
| GPU描画 | wgpuなどを候補として検証 |
| ローカルIPC | Unix Domain Socket |
| リモート通信 | QUIC / Quinn |
| 暗号化通信 | TLS / rustls |
| 映像Codec | H.264 |
| GPU Buffer共有 | DMA-BUF |
| Container | Rootless Podman |
| Remote Runtime | exkes |
| Orchestration | Kubernetes |
| 開発ワークスペース | Lapis |
| Lapis UI | GPUI |
| 認証 | OIDC |
| Web互換性テスト | Web Platform Tests |
| CI/CD | GitHub Actions |

GPU描画ライブラリ、永続化形式、IPCシリアライズ形式などは、今後の技術検証で確定する。

## 12. 開発ロードマップ

| Phase | 名称 | 内容 |
| --- | --- | --- |
| 01 | Browser Shell | Tab、Workspace、GPU Compositor、Input Router、Native Overlay |
| 02 | External Browser MVP | Firefox、Chromium、Virtual Wayland、VDSP、Window-per-Tab |
| 03 | Runtime Integration | Podman、exkes、Remote Session、再接続、権限管理 |
| 04 | Lapis Integration | Host Protocol、Workspace連携、Development Preview、GUI埋め込み |
| 05 | Velink Web Engine | HTML、CSS、DOM、JavaScript、Layout、Paint |
| 06 | Advanced Platform | Task Graph、並列描画、最適化、双方向連携、追加OS対応 |

独自Web Engineの開発は、Phase 1〜4と並行して進めることも可能とする。

## 13. MVPの完成条件

**MVP受け入れ基準: 0 / 10**

- [ ] Velink Shellが起動する
- [ ] 複数タブを作成・切り替えできる
- [ ] FirefoxをVelink内で表示・操作できる
- [ ] ChromiumをVelink内で表示・操作できる
- [ ] 異なるブラウザをSplit Viewで同時表示できる
- [ ] キーボード・マウス入力を転送できる
- [ ] ウィンドウ単位でResizeできる
- [ ] 外部ブラウザを終了してもVelinkが動作を継続する
- [ ] Native OverlayからVelinkの操作に復帰できる
- [ ] ホストWayland Socketを外部アプリへ直接公開しない

このチェックリストは実装完了を判定するためのものであり、現在の実装進捗を示すものではない。

## 14. GitHub Issue管理

これまでに登録したIssueとの対応。

| Issue | 対象 |
| --- | --- |
| #1〜#5 | Rust基盤・Web Engine・IPC |
| #6〜#16 | Native Application・Wayland・VDSP |
| #17 | exkes統合 |
| #18〜#20 | Hybrid UI・GPU・Input Router |
| #21〜#23 | Rendering Pipeline |
| #24〜#26 | 外部ブラウザ統合 |
| #27〜#32 | Lapis統合 |

[Velink Issue一覧](https://github.com/kigawa-net/velink/issues)

## 15. 未確定事項・技術的課題

| 項目 | 課題 |
| --- | --- |
| Lapis | Linux・Wayland対応の実機検証 |
| Lapis連携 | Protocolの公開範囲と変更に関する合意 |
| GPUI | Velinkとの直接描画統合の可否 |
| 外部ブラウザ | 内部タブとWayland Windowの対応付け |
| GPU | 描画ライブラリの選定 |
| VDSP | DMA-BUF共有と映像転送の切り替え |
| Remote | GPU利用時のコストとリソース配分 |
| Web Engine | Web標準への準拠範囲 |
| Storage | Profile・Workspaceの永続化形式 |
| OS | Windows・macOSへの移植方式 |
| 性能 | ベンチマーク環境と合格基準の確定 |
| ライセンス | Lapisおよび依存ライブラリの利用条件の確認 |

今回の要件定義では、優先度、性能目標、開発フェーズを暫定的に設定した。最新のソースコードやIssueの進捗との照合、実機検証は行っていない。

## 16. 最終的な製品像

Velinkは、以下の4つの機能を統合したプラットフォームを目指す。

| 機能 | 内容 |
| --- | --- |
| Web Browser | 独自Engineと既存ブラウザを選択して利用する。 |
| Application Workspace | ネイティブアプリケーションをタブや分割画面で管理する。 |
| Development Workspace | Lapisと連携してコード編集、Terminal、Git、AI Agentを利用する。 |
| Remote Workspace | exkesと連携して実行環境を端末から分離する。 |

**Velinkを単なるWebブラウザではなく、アプリケーションと実行環境を抽象化する統合クライアントとして開発する。**
