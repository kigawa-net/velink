# VDSP — Virtual Display Streaming Protocol

Velink と GUI ランタイム（ローカルコンテナ／exkes 上のリモート Runtime）の間で、
画面・入力・状態同期をどう送るかの契約。要件は `docs/requirements-v2.1.md` の
VD-01〜VD-17、責務分界は [velink#17](https://github.com/kigawa-net/velink/issues/17) と
[exkes#21](https://github.com/kigawa-net/exkes/issues/21)。

実装は `crates/velink-vdsp`。**ソケットを開かない・映像をデコードしない**ので、
shell・desktop viewer・将来の agent の三方が同じルールを共有できる。

## 1. 責務分界

| 側 | 持つもの |
| --- | --- |
| Velink | タブ UI、VDSP のデコード・描画、入力の取得、epoch の検証 |
| exkes | GUI Session の作成・lifecycle、Pod 配置、Connection Grant、Gateway |
| GUI Agent | Wayland のキャプチャ／エンコード、入力の仮想 Seat への注入 |

Velink は exkes の Session/epoch を権威として持ち、独自の並行 authority を作らない。
逆に exkes は Velink の UI に依存しない（VDSP はクライアント中立のプロトコル）。

## 2. チャネルとウェアフォーマット

| チャネル | 方向 | 形式 | 用途 |
| --- | --- | --- | --- |
| Control | 双方向 | JSON テキスト | ハンドシェイク、Surface 一覧、resize、stream の開始／停止、切断 |
| Video | agent → client | バイナリ（52 ヘッダ + payload） | 映像フレーム |
| Input | client → agent | JSON テキスト | ポインタ、キー、フォーカス |
| Feedback | client → agent | JSON テキスト | frame ack、デコード統計、デコード失敗の申告 |

Control / Input / Feedback は JSON なので、監査・互換性追加・デバッグが容易。
Video のみバイナリで、デコーダが payload を探すためにパース不要。

### Video ヘッダ（52 バイト、big-endian）

```
 0..4   magic "VDSP"
 4      header version (PROTOCOL_VERSION)
 5      flags: bit0=keyframe, bit1=discontinuity
 6      codec id: 0=raw 1=h264 2=vp8 3=rfb
 7      reserved
 8..16  runtime generation
16..24  display epoch
24..32  stream epoch
32..36  surface
36..40  frame id
40..44  payload length
44..52  timestamp (µs, stream 単位の単調増加)
```

payload length を持つので、リレー経由で切れたフレームはデコード前に拒否できる。

### Codec

`raw`（ローカル／信頼できる経路）、`h264`（VD-08 の既定）、`vp8`、
**`rfb`** — 既存の `velink-remote`（Xvfb + TigerVNC）を VDSP の下に載せるための
レガシー経路。エージェント側にエンコーダが無い間はこれを使い、プロトコルと
epoch の運用だけを先に確立する（§6 Phase 1）。

## 3. Epoch の規則

`Epochs { runtime_generation, connection_epoch, display_epoch, stream_epoch, focus_epoch }`。
**メッセージ種別ごとに必須の epoch が違う**（アーキテクチャ追記 §22）。
受信側は一致しないものを破棄し、送信側の主張を信用しない。

| メッセージ | 必須 epoch | 破棄されるケースの例 |
| --- | --- | --- |
| Video | runtime_generation + display_epoch + stream_epoch | 再ネゴシエーション前のフレーム、再起動前の映像 |
| Input | runtime_generation + connection_epoch + focus_epoch | 切断前のキー、フォーカス移管前のクリック |
| Control / Feedback | runtime_generation + connection_epoch | 前のソケットで発行された制御 |

Epoch は「進む」ものだけがあり、後退はエラー（`EpochError::GenerationNotNewer` 等）。
`runtime_generation` は再起動時に **strictly 新しい値**で更新され、更新した瞬間に
旧世代の Window / Stream / Input が全部無効になる。

### epoch の権威

| epoch | 権威 | 伝え方 |
| --- | --- | --- |
| `runtime_generation` / `connection_epoch` / `display_epoch` / `stream_epoch` | agent | control の stamp。client は `Welcome` で stamp をadoptし、以後は agent の値と照合する |
| `focus_epoch` | client | Input の stamp。agent は新しい値を採用し、古い値を破棄する |

同じキーを両端が別々に発番すると全フレームが破棄されるため、**この表どおりにしか
進めない**。`Hello` 自体は stamp を検証しない（検証する相手がまだ存在しない）。

- `connection_epoch` — 接続ごとに +1。`Session::begin_connect` が自動で進める。
- `display_epoch` — Surface の作成／resize／closed が宣告する。新しい値を採用すると
  それまでの stream は全部破棄される。
- `stream_epoch` — `StreamReady` / `StreamPaused` / `StreamResumed` が宣告する。
  `StreamReady` が現在より大きい epoch を持ち込んだら再ネゴシエーションとして扱う。
- `focus_epoch` — フォーカス移管のたびに +1。移管前に押されていたキーが
  後から届いても届かない。

## 4. 状態機械

### Connection（`state.rs`）

```
Disconnected --Connect--> Connecting --HandshakeAccepted--> Connected
Failed        --Connect--> Connecting
Connected     --TransportLost--> Reconnecting --Connect--> Connecting
Connecting    --TransportLost|HandshakeRejected--> Failed
Connecting|Reconnecting --RetryExhausted--> Failed
*             --Close--> Disconnected
```

**切断は Session 終了を意味しない。** `Connected → Reconnecting` を経て
同じ Session を引き直し、stream はそのままの状態で並行して維持される。
初回接続の失敗だけが `Failed`（再試行は明示的な `Connect`）。

### Stream（`state.rs`）

```
Negotiating --Ready--> Active --Pause--> Paused --Resume--> Active
Active|Paused --Renegotiate--> Negotiating --Ready--> Active
Negotiating|Active|Paused --Close--> Closed / --Fail--> Failed   （終端）
```

`StreamPaused` を既に `Paused` の stream に受け取る、`StreamReady` を
`Active` に受け取る、は**再接続後の再同期**でありエラーにしない。

### Runtime 再起動

再起動は Connection の遷移ではなく **epoch の更新**として扱う
（`Session::runtime_restarted`）。stream を消し、codec を初期化し、
generation を進める。Transport の回復と runtime の作り直しを混同しないこと
（velink#17 の受け入れ条件）。

## 5. ハンドシェイク

1. client → agent: `Hello { version, codecs[], max_width, max_height, features[] }`
2. agent → client: `Welcome { version, codec, width, height, surfaces }`

規則（`negotiate::negotiate`）:

- `version = min(client, agent)`。`MIN_PROTOCOL_VERSION` 未満なら拒否。
- codec は **client の preference 順**で最初に双方が持つもの。agent が優先しても
  client がデコードできない物は選ばない。
- geometry は双方の最大値の小さい方。どちらかが 0 なら拒否。

このあと `Session::handshake_accepted(codec, width, height)` で Connection が
`Connected` になる。以降の `Hello` / `Welcome` は無視（`Applied::Unchanged`）。

## 6. フェーズ

| Phase | 内容 | 依存 | 状態 |
| --- | --- | --- | --- |
| 0 | スキーマ・epoch・状態機械・ネゴシエーション（本ドキュメントと `velink-vdsp`） | なし | ✅ |
| 1 | エージェント側 `/vdsp`（`Codec::Rfb` で既存 VNC を中継）+ client adapter、ローカル E2E | なし | ✅ |
| 2 | exkes の GUI Session API・Connection Grant・QUIC Gateway（VD-07） | exkes#21 #34 #35 #36 | ⬜ |
| 3 | h264 エンコード（VD-08/VD-16）、adaptive bitrate（VD-10）、frame drop（VD-11）、複数 Surface（VD-09） | Phase 1〜2 | ⬜ |

Phase 1 で「リモートアプリの GUI をタブで開く」が **exkes を介さず**手元で通る。
Phase 2 で transport と認証だけを差し替え、epoch と state machine はそのままで
exkes の GUI Session に乗る。

### Phase 1 の使い方

サーバーは `/vnc` の隣に `/vdsp` を出す（同じ single-session スロットと
allowlist、デプロイ手順は `docs/remote-desktop.md` と同じ）:

```sh
velink-desktop remote ws://127.0.0.1:8080/vdsp
```

viewer の見た目と RFB デコーダは `/vnc` と同じ。違うのは入力の経路だけ:

- キー／ポインタ／スクロールは semantic な `Input` として送られる。
  US 配列以外・IME・クリップボード同期は `/vnc` と同じく未対応。
- ウィンドウのフォーカスを失うと agent 側の押下状態が全部解放される。
  戻したときは続きから操作できる（再接続ではない）。
- video 受領ごとに `FrameAcked` が返る。体感は変わらない。

## 7. 認証（Phase 2 の契約）

- 接続は exkes が発行する**短命・単回使用の Connection Grant** を最初の control
  フレーム（`Hello` の `features` ではなく独立した認証フレーム）で提示する。
  grant は principal / session / runtime generation に束縛される。
- Deep link に access token や grant を埋め込まない（velink#17 / exkes#21 の明記）。
- 入力は既定で 1 名のみ。複数 viewer は許可し、`focus_epoch` の更新で制御権を移す。

現時点の exkes API は未認証（exkes#35/#36 未完了）なので、Phase 0〜1 では
`Hello` に認証情報を載せない。

## 8. Phase 1 で決めた中継の形

- **agent → client**: VNC サーバから読んだバイト列を 1 フレームの Video に包む。
  最初のフレームだけ `keyframe|discontinuity` を立てる。RFB のハンドシェイクも
  ここで通る（VDSP は RFB の上にある層であって、置き換えない）。
- **client → agent**: viewer は semantic な `Input` フレームを送る
  （`vdsp_client::display_semantic` が minifb のキー／ポインタを `InputBody` に
  変え、`bridge_semantic` が live の epoch で stamp して text 送信）。
  RFB ハンドシェイクの応答だけは従来どおり binary で通す（viewer の RFB
  デコーダは変えない）。agent 側の解釈は `velink-vdsp::relay` が既に持つ。
  binary 中継（`bridge`＋`on_viewer_bytes`）は旧 agent との互換のために残す。
- **入力の解放**: `Focus{focused:false}` で agent は押下中のキーとボタンを全部解放する。
  フォーカス喪失でキーが押しっぱなしになるのを防ぐ。client はフォーカス変化で
  必ず `Focus` を送り、`focus_epoch` を進める（`ClientRelay::focus`）。
- **feedback**: client は受領した video frame ごとに `FrameAcked{surface, frame_id}`
  を返す（`ClientRelay::feedback`→ 両 bridge）。さらに 2 秒ごとに `Stats{fps,
  bitrate_bps, dropped}` を送る（`StreamStats` が frame_id の番兵で欠番を数える。
  再接続級の跳びは再同期として数えない）。agent は epoch を検証して捨てる
  （現段階では統計を取らない）。将来の adaptive bitrate（Phase 3）はここを読む。
- **権威の分離**: §3 の表どおり。`Welcome` の stamp が connection epoch と
  runtime generation を伝える。

## 9. 既存経路との関係

- ローカルのコンテナ GUI は既に `velink-remote` の RFB over WebSocket で動いている
  （`docs/remote-desktop.md`）。Phase 1 はこれを VDSP の下に置くだけで、
  ZRLE / Hextile / Raw のデコーダは `velink-desktop remote` のものを流用する。
- タブへの統合は `ContentTarget` の remote 表示経路が担う。表示経路が無い間は
  `velink run <remote-app>` は deploy を案内して exit 3（`docs/cli.md` §5d）。
