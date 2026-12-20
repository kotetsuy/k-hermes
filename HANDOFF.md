# K-Hermes — HANDOFF

更新日: 2026-12-20
状態: Linux x86_64 と macOS arm64 向け Rust PoC 0.2.0 を実装。起動方法は [README.md](README.md) を参照。

## 0.2.0 の実装状況（2026-12-20）

- `sh install.sh` でのインストール後は、`khermes host` で共通 Host を起動する。`current_directory` モードでは `src/directory.rs` が起動時の作業先をセッション内で登録し、許可範囲外のフォルダは初回承認を求める。
- 引数なしの `khermes` と `khermes chat DIR` で Codex CLI に MCP サーバーを登録して起動する。旧版の固定試験は引き続き利用できる。
- `src/jobs.rs` で作業先と権限を検証し、`src/host.rs` の直列キューで `host_task` と `host_continue` を扱う。新しい依頼のたびに Host Codex を起動する。継続時に渡すのは直前の指示と報告であり、作業ファイルは同じ場所に残る。
- `src/executor.rs` が Host Codex 用の MCP ツール `run` を提供する。Linux は Bubblewrap、macOS は sandbox-exec を使い、要求された権限でコマンドを起動する。GPU の利用と書き込みは設定例ではタスクごとに手動承認する。従来の許可リストには影響しない。
- リリース版の自動テスト 30 件が合格した。新しい結合テストは Codex CLI をスクリプトで代替し、登録、継続、権限の拒否、タイムアウト、キャンセルと次のタスクへの移行を確認した。開発サンドボックスでは名前空間の作成が拒否されるため、実機の検証には README 冒頭の sandbox-check を使用する。
- Host Codex に作業先の名前と相対パスの使い方を伝え、書き込み時に同名の子ディレクトリを作る典型的なシェルコマンドを実行前に検査する。MCP 経由で `mkdir -p demo && cd demo` が拒否されることを確認した。既存ファイルの移動は行わない。

## 0.1.0 の検証記録

- `target/release/khermes` をビルドし、リリース版のテスト 17 件に合格。MCP 経由で CPU 試験の登録、Host 標準入力による承認、直列実行、結果取得、拒否を確認した。
- `src/protocol.rs` が MCP stdio を処理し、`src/ipc.rs` が専用ディレクトリで Host と通信する。Unix ソケットの bind が拒否されたため、起動ごとに別のディレクトリを使う。キューと承認は `src/host.rs`、固定試験は `src/backend.rs` に実装した。
- サンドボックス内では `/dev/kfd` を開けず、HIP 試験は `failed` になった。`codex-check` ではユーザー名前空間に関する警告が出た。
- ユーザー提供の Linux 実機ログでは `/dev/kfd` の読み書きと CPU 試験に成功した。`codex-check` は警告なしで `gpt-6.3-astra` の一時スレッドを作成した。この接続試験では推論を行わない。
- 実機での `run hip-benchmark` は `verified: true`。同じ 16 MiB 領域に 32 回書き込み、同期まで 0.857216 ms、実効書き込み速度は 626.30 GB/s だった。計測後に最終値を全バイト照合した。キャッシュの影響を分離していないため、物理メモリの持続帯域はこの値から判断できない。
- `codex-benchmark DIR REQUEST_ID` を追加した。Codex app-server の一時スレッドから MCP 経由で実機 Host に接続し、初回依頼では承認待ちと期限切れ（`timed_out`）の受信を確認した。手順は [README.md](README.md) を参照。
- 実機の Host を再起動し、依頼 `hip-check-02` で `queued → awaiting_approval → running → succeeded` を確認した。Host 端末での手動承認後、MCP 経由で `verified: true`、16 MiB × 32 回、1.038105 ms、517.16 GB/s を受信した。時間は HIP の書き込みと同期のみ。Codex app-server のツール呼び出しは Rust が制御した（`turn_started: false`）。
- 自然言語で試験を依頼する `target/agent/khermes agent DIR PROMPT` を追加。Host の実行ファイルを置き換えずにビルドできる。実機への `agent-mcp` による機能照会を確認した。サンドボックス内での `codex exec` は起動時に読み取り専用ファイルシステムのエラーで停止した。ログイン済み端末ではモデルが host_hip_benchmark を選択したが、exec モードで対話式承認を利用できず停止した。対策として 3 ツールに限り起動時の approval_mode を設定した。当時の Host は手動承認で検証した。テストでは CLI をスクリプトで代替し、CPU 試験の承認から結果取得までを検証した。
- 修正後の自然言語依頼で実機 Host のタスクを確認した。手動承認後に `host_status` から `succeeded` と `verified: true` を取得した。16 MiB × 32 回、0.691204 ms、776.72 GB/s。ユーザー提供の最終 JSON の `host.task` と直接取得した結果で依頼 ID、タスク ID、全測定値が一致した。`agent_report` も同じ測定条件、速度、時間、読み戻し成功を報告した。推論はログイン済みの実機端末で実行した。
- `target/agent/khermes team DIR PROMPT` を追加した。計画用の Main が標準 Sub 2 個に試験方法と合格条件を分担させる。計画側に K-Hermes MCP は登録せず、完了記録を確認してから統合案を別の実行用セッションに渡す。CLI を代替した結合テストで計画の受け渡しと CPU 試験の結果取得を確認した。
- 実機で `team` を実行し、Sub 2 個による試験選定と合格条件の検討、Main の統合案、別セッションからの HIP 試験 1 件を確認した。起動 ID は 2 個、完了イベントは 2 件（`activity_count`）。完了イベントごとのスレッド ID は未照合。タスクの `host_status` は `succeeded`、1.112514 ms、482.57 GB/s、`verified: true`。最終 JSON と一致した。
- Host の起動時に `--auto-approve` または `--config` で指定した固定試験だけを自動承認する。既定は手動。実機で CPU と HIP の両方が `approval: allowlist` で成功した。HIP は 0.874159 ms、614.16 GB/s、`verified: true`。同じ通信ディレクトリの全クライアントに適用され、Main のみを認証する機能はない。
- 以下は目標設計を含む。Host と Main は同一ユーザーで動き、専用 OS ユーザーによる隔離、Sub 最大8個での検証、commit の受け渡し、Chrome は未対応。

初回 PoC では、ローカルの Codex 設定に合わせて `gpt-6.3-astra` を使用する。まず Main と Sub 2 個で分業を試し、独立した Host でも同じモデルを指定できるか確認する。確認手順は第7節、受入条件は第9節に記載する。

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

### 2026-12-20 に Linux x86_64 で確認した内容

`~/.codex/config.toml` の設定は `model = "gpt-6.3-astra"`。導入版は `codex-cli 0.179.0`。次のコマンドで、実験機能を追加せずに JSON Schema を生成した。macOS でも同じ手順で導入版とスキーマを記録する。

```bash
codex --version
schema_dir=$(mktemp -d)
codex app-server generate-json-schema --out "$schema_dir"
```

### Host の接続とモデル確認（手順 1〜3 を Linux で確認済み）

| 順序 | app-server の要求・通知 | K-Hermes の処理 |
|---|---|---|
| 1 | `initialize` → `initialized` | 初期化要求の応答を受けてから、クライアントが初期化完了を通知する。 |
| 2 | `model/list` | `nextCursor` があれば次ページも取得し、`data[].model` に `gpt-6.3-astra` があるか記録する。 |
| 3 | `thread/start` | `model` に `gpt-6.3-astra` を指定する。応答の `model`、`sandbox`、`approvalPolicy` が想定と一致するか確認し、`thread.id` を保存する。 |
| 4 | `turn/start` | 必須の `threadId` と `input` を渡す。応答の `turn.id` を取得し、両 ID を K-Hermes の `task_id` に対応付ける。 |
| 5 | `turn/interrupt` | 中断時は `threadId` と `turnId` を指定する。 |
| 6 | `turn/completed` | サーバー通知の `threadId` と `turn.id` を照合し、`turn.status` と実行結果を確認する。 |

初回 PoC では、指定モデルや権限設定が応答と一致しない場合、実機タスクを開始せずに差異を報告する。`turn.status` が `completed` でも、ベンチマークの成功判定には終了コードと所定の成果物を確認する。中断時は対象プロセスの停止を確認してから次のタスクを開始する。

### 両 OS で残る確認項目

- Main と Sub の実際のモデル、権限継承、MCP 呼び出し元を識別できるかを確認する。独立した Host では専用ユーザーの設定と認証を確認する。
- 標準サブエージェントの有効化方法、同時実行数に Main を含むか、ネスト深度、アカウントの利用制限を確認する。Sub 最大8個は設計目標とする。
- 承認要求への応答と、`thread/resume` 後のモデル・権限の再確認を試す。再開時に実行結果が不明なタスクは自動再実行しない。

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

1. Codex 標準サブエージェントを Linux/macOS で確認。Main + Sub 2 で分業と完了通知を検証。
2. Rust MCP server と独立 Host app-server の最小 PoC。型付きタスクを1件実行して結果を Main に返す。
3. 権限境界・承認・直列キュー・タイムアウト・中断を実装。無権限呼び出し、重複依頼、同時依頼、異常終了をテスト。
4. Linux Backend: ROCm/HIP の簡易実行とベンチマーク。macOS Backend: Metal/MLX 等の利用可能機能で同等の検証。
5. Chrome 専用プロファイルで CDP 操作を検証。
6. Sub を最大8へ拡張し、Host が常に最大1、Main/Sub が実機に直接アクセスできないことを E2E テストで確認。
7. 必要に応じ永続化、セッション復旧、監査ログを強化。再起動時は副作用のあるタスクを自動再実行しない。

PoC 完了条件: 両OSで同一 MCP スキーマを使用し、Main が分業結果を統合し、承認済み commit の実機検証結果を受け取れること。権限拒否・キャンセル・タイムアウト・Host 異常終了を再現できること。

## 10. スコープ外・将来拡張

初期版では分散実行、独自スケジューラによる全エージェント制御、Windows 対応、GUI は対象外。将来 Mac から SSH/Tailscale 経由で Linux Host を利用する構成は検討可能だが、初期の Host はローカル1個とする。

## 11. 参照先

- https://github.com/openai/codex
- https://github.com/openai/codex/tree/main/codex-rs/app-server
- https://developers.openai.com/blog/codex-as-a-platform
- [Codex App Server](https://developers.openai.com/codex/app-server/)
- [Codex 設定リファレンス](https://developers.openai.com/codex/config-reference/)
- https://github.com/modelcontextprotocol/rust-sdk

## 12. 引き継ぎ時の注意

現在の検証範囲は冒頭の実装状況を参照する。commit を渡す試験にはテスト用リポジトリを用意する。

Rust 採用、stdio 優先、型付きタスク、外部承認、永続化の後回しは設計上の提案。まず互換性と権限分離を検証し、成立しない場合は独立ハーネス方式への部分的な回帰を検討する。
