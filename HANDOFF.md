# K-Hermes — HANDOFF

更新日: 2026-12-31
状態: 実機の固定試験と模擬 Host で試行管理を共通化。履歴付き実機試験では承認した commit と実行ファイルの SHA-256 を照合する。

## 現在の実装と設計案の違い

起動手順と利用できる引数は [README](README.md) を参照。第 1〜8 節は目標構成と設計案を含む。特に第 4 節の JSON は現行 API にそのまま送信できない。

| 項目 | 実機用 `host` / `mcp` | 模擬用 `mock-host` / `mock-mcp` |
|---|---|---|
| `host_benchmark` | Linux の `hip-benchmark`、macOS の `metal-copy`。Rust が固定試験を直接実行 | 起動時の JSON に定義した固定値を試行順に使用 |
| 登録引数 | 試行管理は右と同じ 6 項目。単発は `request_id`、`profile`、任意の `timeout_sec` | `version=1`、`run_id`、`request_id`、`commit`、`profile`、`timeout_sec` がすべて必須 |
| 承認 | 試行管理は毎回手動。単発 HIP のみ許可リストで自動承認可能 | 試行ごとに手動承認 |
| 判定と復旧 | 試行管理は最大 3 回、読み戻しと GB/s 下限で判定。`native-runs` で復旧。単発はセッション内のみ | 最大 3 回。判定と履歴を保存し、再起動後も同じ依頼を重複実行しない |

模擬用の `hip-benchmark` は [FPS の固定値](examples/mock-fps.json) を使う。実機の同名試験が測るのは書き込み速度（GB/s）であり、FPS の判定基準は適用しない。

## 1. 目的

K-Hermes は OpenAI Codex の標準マルチエージェント機能を活用し、実機アクセスを独立した権限境界に分離するクロスプラットフォーム拡張基盤である。独自の汎用エージェントハーネスを全面的に再実装しない。

- Main (Commander): 1個。サンドボックス内で計画、分業、統合、レビューを担当。
- Sub (Worker): 最大8個。サンドボックス内で実装、調査、テストを並列実行。
- Host (Executor): 1個。独立した Codex セッションとして GPU・ブラウザ等の実機検証を担当。
- 最大構成は合計10エージェント。Host の同時実行タスクは1件。
- 対象: Ubuntu/Linux x86_64 (Ryzen AI MAX+ 395) と macOS arm64 (Apple M5)。
- 実装言語: Rust を第一候補とする。Go への変更は可能だが、初期実装は Rust に統一する。

## 2. 設計変更の背景

当初は全 Codex を独自 app-server クライアント、MCP Broker、Message Bus、Scheduler、Session Manager で制御する構想だった。改訂版では Main/Sub の起動、通信、完了待ち、セッション管理を Codex 標準機能に委譲する。K-Hermes は Host の起動・通信・権限・キュー・OS差分に集中する。

```mermaid
flowchart TD
    U[User / Codex CLI] --> M[Main Codex: sandbox]
    M <--> W[Native Subagents: max 8]
    M <-->|MCP| K[K-Hermes: policy / queue / host lifecycle]
    K <-->|JSON-RPC stdio| H[Independent Host Codex: max 1]
    H --> B{Host Backend}
    B --> L[Linux: ROCm / HIP / XDNA]
    B --> A[macOS: Metal / MLX / Core ML]
    H --> C[Common Chrome CDP]
```

図の Main→MCP は論理的な依頼経路であり、Sub からの呼び出しを標準機能だけで排除できることを意味しない。

## 3. 責務分担

| 機能 | 担当 |
|---|---|
| Main/Sub の分業・メッセージ・完了待ち | Codex 標準サブエージェント |
| Host セッションの起動・再開・停止 | K-Hermes / codex app-server |
| 実機依頼の受理・認可・監査 | K-Hermes MCP server |
| Host タスクの直列化 | K-Hermes queue |
| OS固有機能の検出・実行制御 | HostBackend |
| Chrome 操作 | Host 専用 CDP または既存 MCP |
| ソースコードの受け渡し | Git commit / worktree |
| 永続化 | 初期は必要最小限、復旧要件に応じ SQLite WAL |

## 4. 通信仕様

Main/Sub 間は Codex ネイティブ通信を利用し、独自メッセージバスは作らない。Main と K-Hermes は MCP (stdio を第一候補)、K-Hermes と Host は app-server の JSON-RPC/stdio を利用する。内部は Tokio channel。別プロセスの broker が必要になった場合のみ Unix domain socket を追加する。

### 独自 MCP ツール（提案）

| ツール | 用途 |
|---|---|
| `host_capabilities` | OS・GPU・利用可能なランタイムの取得 |
| `host_execute` | 型付き実機タスクの登録 |
| `host_benchmark` | 許可済みベンチマークの登録 |
| `host_browser` | 許可済みブラウザ操作の登録 |
| `host_status` | タスク状態・結果参照 |
| `host_cancel` | タスク中断 |

登録は task_id を返し、状態取得を非同期化する。任意の shell 文字列を無条件に実行する API は設けない。

依頼例（独自スキーマ案）:

```json
{"version":1,"request_id":"req-001","kind":"benchmark","commit":"<full-git-sha>","profile":"hip-benchmark","timeout_sec":600}
```

結果例:

```json
{"task_id":"task-001","state":"succeeded","exit_code":0,"commit":"<full-git-sha>","metrics":{"fps":200.0},"artifacts":["benchmark.json"],"summary":"Benchmark completed"}
```

数値は例示。実測値ではない。状態は queued / awaiting_approval / running / succeeded / failed / cancelled / timed_out / interrupted。request_id による重複排除、タイムアウト、出力サイズ上限、ログの秘密情報マスキングを実装する。

## 5. HostBackend

| 項目 | Linux | macOS |
|---|---|---|
| GPU | ROCm / HIP | Metal |
| LLM | llama.cpp HIP | llama.cpp Metal / MLX |
| PyTorch | ROCm | MPS |
| AIアクセラレータ | XDNA / Ryzen AI | Apple Neural Engine / Core ML |
| ブラウザ | Chrome CDP | Chrome CDP |
| OSツール | Linux CLI | macOS CLI |

機能はインストール有無だけでなく、権限と簡易実行テストで検出する。未検出の機能は unavailable として返す。

```rust
#[async_trait::async_trait]
pub trait HostBackend: Send + Sync {
    fn platform(&self) -> Platform;
    async fn capabilities(&self) -> Result<HostCapabilities>;
    async fn prepare(&self, task: &HostTask) -> Result<ExecutionPlan>;
    async fn cancel(&self, task_id: &str) -> Result<()>;
}
```

型は今後定義する。OS別実装は cfg(target_os) で選択し、共通 Chrome 実装は再利用する。実際の Codex turn 制御は host_agent に集約する。

## 6. セキュリティ要件

- Main/Sub のサンドボックスを維持する。GPU デバイス・CDP・Host 制御ソケットへの直接アクセスを禁止し、実機で検証する。
- Host は独立した実行境界とし、必要最小限の権限を持つ専用 OS ユーザーまたは同等の隔離を採用する。root/sudo は既定で禁止。
- Host のサブエージェント起動は禁止する方針とし、実際の設定で強制できるか確認する。
- Main/Sub の権限継承と MCP 呼び出し元識別は Codex の導入版で確認する。モデルが申告する agent_id は認証情報にしない。
- Main のみが実機実行を認可できることを信頼できる仕組みで証明できない場合は、外部のユーザー承認を必須にする。識別不能な呼び出しを自動承認しない。
- 承認はタスク種別、commit、引数、対象、期限に紐付ける。実行時に再検証する。
- Git worktree は競合防止でありセキュリティ境界ではない。Host に渡すコードは未信頼として扱い、ビルドスクリプトも含め隔離・承認する。
- Chrome は専用プロファイルを使用し、CDP を外部公開しない。通常のブラウザプロファイル、キーチェーン、個人ファイルを共有しない。
- Host に汎用の無制限 shell 権限を与えない。MCP 入口の検査だけでは Host 自身の操作を制限できないため、OS側の権限境界も必要。
- 監査ログを保存し、秘密鍵、トークン、Cookie を出力しない。

## 7. Codex 互換性確認

初回実装前に `codex --version`、`codex app-server --help`、公式設定リファレンス、導入版の app-server スキーマを確認する。対応していれば `codex app-server generate-json-schema` で型定義を取得する。

候補メソッド: initialize / initialized / thread/start / thread/resume / turn/start / turn/interrupt / turn/completed。名称・引数・通知・承認応答は導入版に合わせる。

標準サブエージェントの有効化設定、最大数の設定キー、Main を含むかどうか、ネスト深度、カスタムエージェントの権限継承を確認する。以前の会話で提示された `max_concurrent_threads_per_session` 等を未検証のまま採用しない。目標は Main 1 + Sub 最大8 + Host 1。アカウント側の同時実行・利用制限も確認する。

## 8. リポジトリ構成案

```text
k-hermes/
├── Cargo.toml
├── src/
│   ├── main.rs
│   ├── mcp.rs
│   ├── host_agent.rs
│   ├── permissions.rs
│   ├── task_queue.rs
│   ├── contract.rs
│   ├── validator.rs
│   ├── run_state.rs
│   ├── protocol.rs
│   └── backend/
│       ├── mod.rs
│       ├── linux.rs
│       ├── macos.rs
│       └── chrome.rs
├── config/
│   ├── default.toml
│   ├── linux.toml
│   └── macos.toml
├── prompts/
│   ├── host-linux.md
│   └── host-macos.md
├── .codex/agents/
├── tests/
├── AGENTS.md
├── README.md
└── HANDOFF.md
```

依存候補: tokio, serde, serde_json, rmcp, tracing, async-trait, thiserror。SQLite は必要になってから追加。バージョンは実装時に固定する。

正式名称 K-Hermes、リポジトリ k-hermes、CLI khermes、設定 khermes.toml、状態ディレクトリ .khermes/。名称の重複・商標・ライセンスは未確認。

## 9. 実装順序と受入条件

### 9.1 三つの責務

- **Harness（実行環境）** — K-Hermes が依頼仕様、認可、実行上限、証跡と検証を管理する。Host の文章による完了報告は合否判定に使わない。
- **Loop（検証と修正）** — Main が検証結果から修正案を作る。K-Hermes は試行回数と期限を管理し、上限を超えた実行を拒否する。
- **Graph（作業の依存関係）** — Main が Codex 標準機能で分業と統合を行う。独自のグラフ実行エンジンは追加しない。

### 9.2 最初のタスクと判定基準

模擬 Host の設定は [FPS 下限](examples/mock-fps.json) と [レイテンシー上限](examples/mock-latency.json) を参照。`metric` に指標名、`minimum` または `maximum` の一方に境界値、`mock_values` に 3 回分の数値を指定する。境界値と等しければ合格。`conditions` の必須 7 項目はすべて空白以外の文字を含む文字列にする。

まず Sub を使わず、Main から承認済みの HIP ベンチマークを1件依頼する。以下は第4節の通信とは別に K-Hermes が保持する実行仕様の例。数値は PoC 用の仮設定。

```json
{
  "run_id": "run-001",
  "profile": "hip-benchmark",
  "required_artifact": "benchmark.json",
  "min_fps": 200.0,
  "max_attempts": 3,
  "timeout_sec_per_attempt": 600
}
```

開始時に仕様と検証器の版を固定する。プロファイルにモデル、入力、バッチサイズ、ウォームアップ、計測範囲、集計方法、正しさの検査を定義する。未定義なら測定を保留する。200 FPS はこの例に限る。Mac では別プロファイルと基準を用いる。

検証器は第4節の結果に加え、隔離した実行環境で収集した成果物を読む。実行成功、終了コード0、承認済み commit と計測条件の一致、必須ファイルの存在と形式、正しさの検査合格、有限な数値の FPS が下限以上、の全条件を要求する。検証器と基準は修正対象の worktree から変更できないようにする。

**境界テスト** — 他条件が同じなら 200.0 は合格、199.9 は不合格。FPS 欠落、別 commit のログ、正しさの検査失敗は高速でも不合格。第4節の `succeeded` は個別の実行成功のみを表す。

### 9.3 修正ループと復旧

1. 一連の作業を run_id、各試行を task_id で追跡する。同じ依頼の通信再送は同じ request_id で既存の結果を返す。同一 ID で内容が違えば拒否する。
2. 不合格時は検査名、期待値、実測値、証跡の場所、修正可能性を Main に返す。例は「FPS 下限200、実測199.9、正しさ合格」。Main は変更点を1件に絞り、新 commit と新 request_id で再依頼する。第6節に従い認可を再確認する。
3. 初回を含め最大3回。毎回、合格を先に判定する。権限や入力の不足は即時停止し、同一原因で有効な修正案が尽きた場合も打ち切る。

| run の判定 | 条件 | Main に返す内容 |
|---|---|---|
| `pending` | キュー待ち、承認待ち、実行中 | 現在の試行状態 |
| `retryable` | 修正可能な不合格で試行枠が残っている | 検査名、期待値、実測値 |
| `accepted` | 全検査に合格 | commit、計測値、証跡 |
| `blocked` | 続行に情報・権限・状態確認が必要 | 不足項目と再開条件 |
| `exhausted` | 試行上限到達または改善策なし | 試行履歴と未達条件 |

ユーザーの取消は別扱いで `cancelled` を維持し、再試行しない。Host 異常終了で実行結果が不明なら `interrupted` を記録し、run は `blocked` とする。

初期版から K-Hermes 管理下の `.khermes/runs/<run_id>/` に仕様、試行履歴、認可参照、成果物参照、検証結果を保存する。実行前に依頼 ID と開始状態を永続化し、再起動時は照合を優先する。副作用のある操作を自動再送しない。

### 9.4 実装の段階と完了条件

1. **単一タスク** — 第7節の互換性確認後、Rust MCP と模擬 Host で依頼から結果取得まで通す。実機接続前に第6節の隔離、認可、直列キューを検証する。
2. **検証器** — 固定データで第9.2節の全ケースを自動テストする。最初に不正な成果物を拒否できることを確認する。
3. **修正ループ** — 2回目で合格、権限不足で停止、3回失敗、重複依頼、取消、タイムアウト、Host 異常終了と再起動を再現する。4回目の実行と二重実行がないことを確認する。
4. **実機** — Linux の ROCm/HIP と macOS の Metal/MLX 等で同一 MCP スキーマを検証する。Chrome は専用プロファイルで別途検証する。
5. **分業** — Main + Sub 2 から最大8へ拡張する。実装とテスト作成を並列化し、Main が統合した commit でテスト合格後に Host へ渡す。必須工程が失敗したら後続を止め、統合 commit が変われば旧結果を無効化する。

PoC 完了には上記に加え、両OSの E2E で Host 同時実行数が最大1、Main/Sub の直接実機アクセスが拒否され、承認対象と最終証跡が一致することを要求する。改善の比較には初回合格率、最終合格率、停止理由別件数、試行回数、所要時間をプロファイル別に記録する。

## 10. スコープ外・将来拡張

初期版では分散実行、独自スケジューラによる全エージェント制御、Windows 対応、GUI は対象外。将来 Mac から SSH/Tailscale 経由で Linux Host を利用する構成は検討可能だが、初期の Host はローカル1個とする。

## 11. 参照先

- https://github.com/openai/codex
- https://github.com/openai/codex/tree/main/codex-rs/app-server
- https://developers.openai.com/blog/codex-as-a-platform
- https://developers.openai.com/ja-JP/docs/config-file/config-reference
- https://github.com/modelcontextprotocol/rust-sdk

- [@thedelost の記事（2026-12-09）](https://x.com/thedelost/status/2130631025994629299)
- [記事を引用した解説](https://icorer.com/icorer_blog/posts/ai/harness-vocabulary-diffusion/)

第9節は前回の二次資料に基づく要約を K-Hermes に適用した設計案。具体的な閾値、保存形式、テスト手順は本プロジェクト向けの提案。

## 12. 引き継ぎ時の注意

実機のワーカー管理は [native.rs](src/run_state/native.rs)、通常タスクとの実行順制御は [host.rs](src/host.rs) にある。`cargo test --locked --test mcp` は実機 Host の登録、取消、復旧を確認する。`cargo test --locked --bin khermes run_state::native` は子プロセスで固定の計測結果を返し、GPU を使わずに再試行と停止を確認する。

共通の入力仕様は [contract.rs](src/contract.rs)、証跡の検査は [validator.rs](src/validator.rs)、承認・直列実行・復旧は [run_state.rs](src/run_state.rs) にある。`cargo test --locked` で境界値、試行上限、停止と復旧を確認できる。MCP 経由の承認、再起動後の重複排除、2 回目での合格は `cargo test --locked --test benchmark` で個別に確認できる。

[実機試験](tests/gpu_acceptance.py) では HEAD とバイナリの SHA-256 を独立に照合する。ビルド入力の確認は [build.rs](build.rs)、ワーカーの照合は [provenance.rs](src/provenance.rs) を参照。[チャットの隔離検査](tests/isolation_acceptance.py) と [呼び出し元の判定](src/isolation.rs) は Codex が提供するサンドボックスと stdio メタデータに依存する。OS ユーザーを分けた証跡の保護と Chrome CDP 実機試験は別途検証する。模擬 Host は Git オブジェクトを取得せず、証跡の `correct` に固定値 `true` を書き込むため、これらの受入条件は模擬試験だけでは確認できない。
