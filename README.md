# K-Hermes 0.1.0

Linux 用の実機試験 PoC。Rust の Host が固定の CPU 試験と HIP ベンチマークを直列に実行する。MCP クライアントから任意のコマンドやソースコードは渡せない。Codex app-server の接続試験は独立したコマンドで行う。

## この環境での動作確認

ビルド済みの Linux x86_64 バイナリをリポジトリのルートから実行する。

```bash
./target/release/khermes capabilities
./target/release/khermes run cpu-smoke
./target/release/khermes codex-check
```

`cpu-smoke` は 1 から 100 万までの和が 500000500000 になることを確認する。経過時間はコンパイラの最適化に左右されるため、性能比較には使わない。

`codex-check` は一時的な CODEX_HOME で codex app-server を起動し、モデル一覧と一時スレッドの設定を照合する。期待値は gpt-6.3-astra、readOnly、networkAccess=false、approvalPolicy=never。推論やコマンド実行は依頼せずに終了する。設定が一致しても OS の隔離やアカウントの推論権限は保証できない。

GPU が利用できる Linux 端末での単体試験は次のとおり。

```bash
./target/release/khermes run hip-benchmark
```

`/dev/kfd` の読み書き権限、対応する DRM デバイスと `/opt/rocm/lib/libamdhip64.so` が必要。既定の GPU で 16 MiB の領域をウォームアップ後に 32 回書き込み、同期後に全バイトを読み戻して検証する。fill_GB_s は書き込んだ合計バイト数を同期までの秒数と 10⁹ で割った値。読み戻し時間は含まない。

## Host の自動承認

既定では CPU と HIP の各試験を手動承認する。指定した試験だけを自動で実行するには、Host を起動するときに許可リストを渡す。次の例では CPU と HIP を両方許可する。

```bash
mkdir -p -m 700 .khermes-ipc
./target/release/khermes host "$PWD/.khermes-ipc" --auto-approve cpu-smoke,hip-benchmark
```

CPU だけ自動承認する場合は `--auto-approve cpu-smoke` を使う。HIP は承認待ちになる。機能照会は常に承認不要。未知の名前、重複、ワイルドカードは起動時に拒否する。

設定を保存する場合は次の方法で起動する。`--config` の使用時のみ、TOML の解析に `/usr/bin/python3`（3.11 以上）の標準ライブラリを使う。

```bash
mkdir -p -m 700 .khermes-ipc
# 初回のみ。既存の設定は上書きしない
test -e khermes.toml || cp khermes.example.toml khermes.toml
./target/release/khermes host "$PWD/.khermes-ipc" --config "$PWD/khermes.toml"
```

[設定例](khermes.example.toml) の `approval.auto_approve` を編集し、Host を再起動すると反映される。空配列なら全試験を手動承認する。設定の自動探索は行わない。`--config` と `--auto-approve` は併用できない。`limits.max_concurrent` は 1 固定、`limits.timeout_sec` は実行時間の上限（1〜600 秒）。上限を超える依頼は拒否する。`agent` と `team` は 30 秒を指定する。

通信ディレクトリにアクセスできるすべてのクライアントが許可済み試験を開始できる。信頼できる環境で使い、Host の実行ファイルと設定ファイルを保護する。停止は Host 端末で Ctrl+D。オプションを付けずに再起動すると手動承認に戻る。

設定は Host の起動ログと次のコマンドの `auto_approve` で確認できる。タスクの `approval` は `allowlist` または `manual`。以下の手順で承認入力が必要なのは手動承認の場合だけ。

```bash
./target/release/khermes call "$PWD/.khermes-ipc" host_capabilities '{}'
```

## Main と Sub 2 個で実機試験を計画する

起動中の Host とログイン済みの Codex CLI を使う。端末 A で Host を起動し、端末 B から次のコマンドを実行する。Host の起動手順は次節を参照。

```bash
./target/agent/khermes team "$PWD/.khermes-ipc" '実機GPUのHIP書き込み速度と読み戻しを確認して'
```

1. 計画用の Codex セッションで Main が標準サブエージェントを 2 個起動する。一方が試験方法を、もう一方が合格条件と注意点を検討する。この段階では K-Hermes の MCP サーバーを登録しない。
2. Main が回答を統合する。Rust 側は [Codex CLI の JSONL イベント](https://github.com/openai/codex/blob/main/codex-rs/exec/src/exec_events.rs) から起動と完了を確認する。計画が空の場合や完了を確認できない場合は試験を登録しない。
3. 別の実行用 Codex セッションに元の依頼と統合案を渡す。ここではサブエージェントを無効にし、単独の `agent` と同じ MCP ツールを登録する。手動承認の場合は実機側で内容を確認して承認する。
4. 出力の `team.workers` に起動したスレッド ID、`team.plan` に統合案、`agent_report` に実行後の報告、`host` に実機の応答が入る。`team.completion_evidence` が `thread_ids` の場合は各 ID の完了を照合した。`activity_count` の場合は完了イベントの件数で判定し、個々の ID との対応は未確認。

計画用セッションの制限時間は 240 秒。実行用セッションは 220 秒。計画と実行で別のスレッドを使い、会話履歴は共有しない。単独の `agent` よりモデル利用量が増える。Host は固定試験用の Rust プロセスであり、専用 OS ユーザーによる隔離は未実装。

## 自然言語で実機試験を依頼する

`agent` はログイン済みの Codex CLI で `gpt-6.3-astra` の推論を開始する。依頼文とツールの結果がモデルに送られ、アカウントの利用枠を消費する。推論を行う端末には Codex の動作に必要な書き込み権限とネットワーク接続が必要。Host を先に起動し、承認用の端末を開いておく。

```bash
# 実機の端末 A（起動済みなら不要）
mkdir -p -m 700 .khermes-ipc
./target/release/khermes host "$PWD/.khermes-ipc"
```

```bash
# 端末 B（プロジェクトのルートから実行）
./target/agent/khermes agent "$PWD/.khermes-ipc" '実機のGPUでHIPの書き込み速度を測り、読み戻し結果も報告して'
```

端末 A に表示されたプロファイルと端末 B の依頼 ID を照合する。許可する場合は 60 秒以内に端末 A で `approve <タスクID>` を入力する。依頼を「実機の GPU アクセス可否だけ調べて」に変えると、機能照会だけを依頼できる。

推論の開始前に Host への接続を確認する。Host が停止している場合は先に端末 A を起動する。

モデルには引数なしの `host_capabilities`、`host_cpu_smoke`、`host_hip_benchmark` を提示する。非対話モードで MCP 呼び出しを開始できるよう、この 3 ツールだけに [Codex のツール別設定](https://developers.openai.com/codex/config-reference/) で `approval_mode = "approve"` を起動時に指定する。実機での承認方法は Host の許可リストで決まる。測定は 1 回の起動につき 1 件まで。試験の登録、状態照会、結果検証は Rust 側が行う。MCP の待機上限は 125 秒、Codex 全体は 220 秒。待機が切れた場合は Host 側の状態を確認してから再試行する。

標準出力の JSON にはモデルによる説明 `agent_report` と実機の応答 `host` が含まれる。測定成否は `host.task` で確認する。機能照会だけなら `host.capabilities` が返る。モデルの説明文と数値の一致は自動判定しない。

`codex exec` は一時ディレクトリで read-only、シェルツール無効、サブエージェント無効の設定で実行する。個人の config.toml は読み込まず、認証は既存の Codex ログインを使用する。実行用バイナリは稼働中の Host と分けて `cargo build --profile agent --locked` で作成できる。

## 推論を使わず Codex app-server から HIP 試験を依頼する

実機とサンドボックスで同じ作業ディレクトリを共有する場合の手順。専用の通信ディレクトリを両方から読み書きできるようにする。ビルドを終えてから Host を起動し、実行中はバイナリを置き換えない。共有バイナリと通信ファイルを変更できる利用者を信頼できる開発環境でのみ使用する。

1. GPU を利用できる端末で、プロジェクトのルートから Host を起動する。

   ```bash
   mkdir -p -m 700 .khermes-ipc
   ./target/release/khermes host "$PWD/.khermes-ipc"
   ```

2. サンドボックス内の同じプロジェクトで次を実行する。新しい測定ごとに依頼 ID を変える。

   ```bash
   ./target/release/khermes codex-benchmark "$PWD/.khermes-ipc" "hip-$(date +%s)"
   ```

3. 実機の Host 端末で依頼 ID、プロファイル、タスク ID を照合し、表示から 60 秒以内にその端末へ `approve <タスクID>` を入力する。拒否する場合は `deny <タスクID>` を入力する。

4. 依頼側は標準エラーに状態変化を表示し、成功時は標準出力の JSON に `task.result.fill_GB_s` と `task.result.verified` を返す。承認期限切れ、拒否、検証失敗の場合は終了コードが非ゼロになる。待ち時間が上限に達してもタスクは自動で再登録しない。Host の状態は次で確認できる。

   ```bash
   ./target/release/khermes call "$PWD/.khermes-ipc" host_status '{"task_id":"TASK_ID"}'
   ```

このコマンドは一時的な CODEX_HOME に K-Hermes の MCP 設定を作成する。Codex app-server の `mcpServer/tool/call` で `host_capabilities`、`host_benchmark`、`host_status` を順に呼び出す。ツールの選択と結果判定は Rust 側で行い、モデルの推論は開始しない。通常の Codex 設定は変更しない。

## Host と MCP の起動

同一ユーザーでの開発用。Host プロセスとクライアントの間に OS ユーザーによる権限分離はない。信頼できる端末の専用ディレクトリで使い、昇格した権限では起動しない。`run` はローカルの単体試験用で承認を経由しない。

端末 A で Host を起動する。手動承認はこの標準入力だけで受け付ける。

```bash
KH_DIR="$HOME/.khermes-poc"
mkdir -m 700 -p "$KH_DIR"
./target/release/khermes host "$KH_DIR"
```

端末 B で依頼を登録する。

```bash
KH_DIR="$HOME/.khermes-poc"
./target/release/khermes call "$KH_DIR" host_execute '{"request_id":"cpu-1","profile":"cpu-smoke"}'
```

端末 A に出るタスク内容を確認し、60 秒以内に表示された `approve <task_id>` または `deny <task_id>` を入力する。端末 B で次の TASK_ID を実際の値に置き換える。

```bash
./target/release/khermes call "$KH_DIR" host_status '{"task_id":"TASK_ID"}'
```

MCP クライアントには次の設定例を使う。両パスは起動環境に合わせる。設定ファイルは自動変更しない。

```toml
[mcp_servers.khermes]
command = "/home/USER/k-hermes/target/release/khermes"
args = ["mcp", "/home/USER/.khermes-poc"]
```

MCP は stdio の JSON-RPC に対応する。上記の 2 ツールに加え、`host_capabilities`（引数なし）、`host_cancel`（task_id）、`host_benchmark`（request_id と profile=hip-benchmark）を提供する。登録時の timeout_sec は 1〜600 秒、既定値は 30 秒。同じ依頼 ID は同一 Host セッション内で重複排除する。上限は完了分を含め 1024 件。

Host は専用ディレクトリをロックし、起動ごとに新しいサブディレクトリで要求と応答を交換する。状態遷移は標準エラーに記録する。Ctrl+D で終了する。再起動後は旧セッションの依頼を再実行せず、結果も引き継がない。通信が切れた場合は再登録の前に Host 側の記録を確認する。

## 再ビルドとテスト

Rust 1.89 以降の安定版と Cargo を使用する。

```bash
cargo build --release --locked
cargo build --profile agent --locked
cargo test --release --locked
```

初回のビルドには依存クレートのキャッシュまたはネットワーク接続が必要。
