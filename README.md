# K-Hermes 0.2.0

Linux と macOS に対応する Codex 拡張。普段の Codex CLI から、実機の Host に自然言語で作業を依頼できる。Host は独立した Codex を起動し、作業用の MCP ツールを通じてコマンドを実行する。CPU と GPU（Linux は HIP、macOS は Metal）の固定試験も同じキューで動く。

## 検証と再試行の PoC

[HANDOFF 第9節](HANDOFF.md) の試行管理は専用の模擬 Host で試せる。試験の条件、指標名、合格基準は Host 起動時の JSON で指定する。[FPS 下限の例](examples/mock-fps.json) は 199.9、200.0 の順に値を返し、2 回目で合格する。[レイテンシー上限の例](examples/mock-latency.json) は 15、11、9 ms の順で、3 回目に 10 ms 以下になる。どちらも固定データであり、実機の性能を示す数値ではない。

初回の依頼だけで試行が自動的に進むことはない。次の例では初回に `retryable` が返る。2 回目を試すには、修正をコミットしてから同じ手順で再依頼する。

端末 A でリポジトリのルートから起動する。保存先には所有者だけがアクセスできるディレクトリを使う。

```bash
cargo build --release --locked
mkdir -p -m 700 .khermes
./target/release/khermes mock-host "$PWD/.khermes" examples/mock-fps.json
```

端末 B で同じリポジトリから依頼する。MCP クライアントから接続する場合は、実行ファイルの引数に `mock-mcp` と端末 A の保存先の絶対パスを指定する。

```bash
KH=./target/release/khermes
"$KH" call "$PWD/.khermes" host_capabilities '{}'
"$KH" call "$PWD/.khermes" host_benchmark \
  "{\"version\":1,\"run_id\":\"demo\",\"request_id\":\"demo-1\",\"commit\":\"$(git rev-parse HEAD)\",\"profile\":\"hip-benchmark\",\"timeout_sec\":30}"
```

模擬 Host では上記の 6 項目が必須。`run_id`、`request_id`、`profile` は英小文字・数字・ハイフン・アンダースコアで 1〜64 文字、`commit` は小文字の十六進数で 40 桁または 64 桁を指定する。`timeout_sec` は承認後の実行時間（1〜600 秒）に適用する。

端末 A で依頼と commit を確認し、60 秒以内に `approve <task_id>` または `deny <task_id>` を入力する。端末 B で次の ID を登録時の値に置き換えて照会する。

```bash
"$KH" call "$PWD/.khermes" host_status '{"task_id":"ここにタスクIDを入力"}'
```

- `host_status` と `host_result` は同じ内容を返す。待機中と実行中は `run_state=pending`。
- `state=succeeded` は試行の実行成功を表す。合格には `run_state=accepted` と `latest_commit` の一致を確認する。過去のタスクを照会した場合、`result` は指定した試行、`run_state` は最新の判定を示す。
- `retryable` なら Main が修正を 1 件に絞り、その run で未使用の commit と保存先全体で未使用の `request_id`（例 `demo-2`）で再依頼する。初回と同じ `run_id`、プロファイル（模擬値を含む設定全体）、制限時間を使い、毎回承認を受ける。模擬 Host は SHA の形式と一致を検査する。Git オブジェクトの存在確認、チェックアウト、ビルドは行わない。
- 3 回目も未達なら `exhausted` になる。改善案が尽きた場合は最新の `task_id` を `host_exhaust` に渡す。実行前または実行中の取消には `host_cancel` を使う。取消後は `cancelled`、承認拒否、期限切れ、実行結果不明の場合は `blocked` で停止する。
- `.khermes/runs/<run_id>/state.json` に仕様と試行履歴、各試行の `<task_id>/benchmark.json` に証跡を保存する。再起動時に未完了の試行を `interrupted` に更新し、自動再送を止める。同じ依頼の再送には記録済みのタスクを返す。同じ `request_id` で内容を変更した依頼は拒否する。独立した試験には新しい `run_id` と `request_id` を使う。保存先ごとに終了分を含めて最大 1024 run を登録できる。
- `host_capabilities` の `stats` に、同名プロファイルの終了済み run を分母とする初回・最終合格率、停止理由別件数、試行数、待ち時間を含む累積所要時間を返す。

## 実機での試行管理

実機の `host` と `mcp` でも、模擬 Host と同じ 6 項目を指定すると試行履歴を保存できる。従来の `request_id`、`profile`、任意の `timeout_sec` だけの依頼は、セッション内の単発試験として動作する。

端末 A で Host を起動する。性能下限を設ける場合は、起動前に [設定例](khermes.example.toml) の `[limits]` に `min_gb_s` を設定し、下の起動コマンドの末尾に `--config khermes.example.toml` を付ける。設定例では単発試験の自動承認も有効になるため、必要に応じて `auto_approve = []` に変更する。

```bash
cargo build --release --locked
mkdir -p -m 700 .khermes/bridge
./target/release/khermes host "$PWD/.khermes/bridge"
```

端末 B で利用可能な機能と判定基準を確認してから登録する。macOS の `metal-copy` はコピー速度、Linux の `hip-benchmark` は書き込み速度を GB/s で測る。既定の下限は 0 で、読み戻しが一致し、計測条件が正しく、速度が有限の正数なら合格する。

```bash
KH=./target/release/khermes
DIR="$PWD/.khermes/bridge"
"$KH" call "$DIR" host_capabilities '{}'
PROFILE=metal-copy
if [ "$(uname -s)" = Linux ]; then PROFILE=hip-benchmark; fi
"$KH" call "$DIR" host_benchmark \
  "{\"version\":1,\"run_id\":\"gpu-demo\",\"request_id\":\"gpu-demo-1\",\"commit\":\"$(git rev-parse HEAD)\",\"profile\":\"$PROFILE\",\"timeout_sec\":30}"
```

- 試行ごとに端末 A で 60 秒以内に `approve <task_id>` または `deny <task_id>` を入力する。HIP の単発試験を自動承認していても、履歴を保存する試行は手動承認が必要。通常の Host タスクと合わせて同時実行は 1 件。
- 端末 B で `"$KH" call "$DIR" host_status '{"task_id":"取得したID"}'` を実行する。合否は `run_state`、速度は `result.actual`、統計は `host_capabilities` の `benchmark.stats` で確認する。
- 下限未達で `retryable` になった場合だけ、同じ run・条件で新しい commit と request_id を指定して再依頼できる。初回を含め最大 3 回。修正を打ち切る場合は最新の task_id で `host_exhaust` を呼ぶ。取消は `host_cancel` を使う。
- 保存先は `DIR/native-runs/<run_id>/state.json` と各試行の `<task_id>/benchmark.json`。模擬用の `runs` とは別に最大 1024 run を保持する。再起動で未完了の試行は `interrupted` になり、同じ依頼を送っても自動再実行しない。
### 承認対象と実行ファイルの照合

履歴を保存する実機試験の `commit` は **K-Hermes 自体の Git コミット**。Host が別プロジェクトをチェックアウトしたりビルドしたりすることはない。

1. ビルド時に `src/` 以下、`build.rs`、`Cargo.toml`、`Cargo.lock` の内容を Git の HEAD と照合し、一致した場合にコミットを埋め込む。Git のない展開先や入力に差分のあるビルドでは、新規の履歴付き試験を `unverified_build` で拒否する。単発試験と模擬試験は従来どおり使える。
2. `./target/release/khermes build-info` でコミットと実行ファイルの SHA-256 を確認できる。起動中の Host は `host_capabilities.benchmark.build` に同じ情報を返す。依頼と異なるコミットは登録前に `commit_mismatch` で拒否する。承認時は端末に表示されたコミットと SHA-256 を確認する。
3. 実行ワーカーは GPU 操作の前に自身のコミットと SHA-256 を再確認する。Host は返された識別情報を承認記録と照合し、証跡の `conditions.build` に保存する。受入時は `run_state=accepted`、`commit_verified=true`、`latest_task_id` と `latest_commit` の一致を確認する。旧版の結果には遡って検証済みの印を付けない。
4. 別コミットで再試行するときは再ビルドし、同じ保存先で新しい Host を起動する。ビルド情報は試行ごとに保存する。照合導入前の run から移行する場合は新しい run を使う。

両 OS の `~/k-hermes` で `cargo build --release --locked` の後に `python3 tests/gpu_acceptance.py` を実行すると、別コミットの拒否、実機測定、証跡の照合、再起動後の重複排除を確認できる。結果は `target/gpu-acceptance.*/` に残る。チェックサムには macOS の `/usr/bin/shasum` と Linux の `/usr/bin/sha256sum` を使用する。

この照合はビルド環境と Host を信頼する前提で、署名による配布元の保証や同一ユーザーによる証跡改変の防止は含まない。

## 起動したフォルダを作業先にする

共通の前提はログイン済みの Codex CLI と Rust 1.89 以降。OS ごとに以下も用意する。

| OS | 設定の読み込み | 作業コマンドの実行 |
| --- | --- | --- |
| macOS | Homebrew の Python 3.11 以降（`brew install python`） | `/usr/bin/sandbox-exec` と Command Line Tools（`xcode-select --install`） |
| Linux | Python 3.11 以降（`/usr/bin/python3`） | Bubblewrap（`/usr/bin/bwrap`） |

macOS では `/opt/homebrew/bin/python3`、`/usr/local/bin/python3` の順に探す。標準の Python は使わない。CPU 試験、作業依頼、継続、承認は両 OS で利用できる。HIP 試験と作業依頼の GPU 権限は Linux の ROCm 環境専用。macOS では共通設定の GPU 許可を無効にし、HIP の依頼を拒否する。Mac の固定試験 `metal-copy` には毎回 Host 端末での手動承認が必要になる。

**端末 A** で最初にインストールし、Host を起動しておく。

```bash
cd ~/k-hermes
sh install.sh
export PATH="$HOME/.local/bin:$PATH"
khermes sandbox-check . && khermes host
```

ビルド済みの場合は `sh install.sh --prebuilt` を使える。実行ファイルは `~/.local/bin/khermes`、設定は `~/.config/khermes/khermes.toml`、通信先は `~/.local/state/khermes/bridge`。インストール時に既存の設定は上書きしない。コマンドが見つからない場合は `export PATH="$HOME/.local/bin:$PATH"` を実行する。

**端末 B** でプロジェクトのフォルダに移動して起動する。

```bash
mkdir -p ~/projects/sample
cd ~/projects/sample
khermes
```

初回は端末 A の絶対パスを確認し、120 秒以内に表示された `allow <ID>` または `deny <ID>` を入力する。承認後、端末 B の Codex に「このフォルダ直下に hello.txt を作り、K-Hermes と書いて」と依頼すると、保存先は `~/projects/sample/hello.txt` になる。別のプロジェクトではそのフォルダに移動して新たに `khermes` を起動する。Host の再起動は不要。

**承認の範囲**　[初期設定](khermes.current.toml) では、フォルダを許可すると、その中の読み取り、書き込み（削除を含む）、Linux での GPU を使う依頼を Host が自動承認する。作業範囲にはサブフォルダも含まれる。フォルダの登録は起動した Host の終了時まで有効。子フォルダを別の作業先として開く場合は、そのフォルダを新たに登録する。Host を終了するには Ctrl+D を押す。ネットワーク分離は Host Codex が実行する作業コマンドに適用され、モデルへの送信は含まれない。

よく使うプロジェクトで初回確認も省く場合は、設定ファイルの既存の `[workspace]` 節で `allowed_roots` を変更し、Host を再起動する。指定先は実在するディレクトリに限る。

```toml
[workspace]
mode = "current_directory"
allowed_roots = ["~/projects", "~/llama.cpp"]
```

登録した親ディレクトリとその配下を自動で許可する。Host に渡すのは起動時のディレクトリだけ。ホーム全体、通信先や Host 本体を含むフォルダなどは登録できない。MCP の `host_task` に `workspace` を渡す必要はない。書き込みと GPU を毎回確認したい場合は `[permissions]` の `workspace_write` と `gpu` を `"ask"` に変更する。

## Mac での Xcode ビルドと iPhone へのインストール

標準の場所にある `/Applications/Xcode.app` を使う。`~/.config/khermes/khermes.toml` の既存の `[permissions]` に `xcode = "ask"` を追加し、Host とチャットを再起動する。未指定または `"deny"` では無効。`"allow"` は指定できない。

プロジェクトのフォルダで起動したチャットに「Host の xcode ツールでスキームを確認し、接続中の iPhone 向けにビルドして」と依頼する。転送する場合はインストールも明示する。新しい `host_task` で `capabilities` に `workspace_write` と `xcode` を指定する。フォルダの許可とは別に、継続時も毎回 Host 端末で内容を確認して 60 秒以内に `approve <ID>` を入力する。

**承認は依頼全体に適用される。** 専用ツールは通常の `run` の隔離対象外で、Xcode とプロジェクトのビルドスクリプトが Mac のユーザー権限で動く。作業先の外のファイル、ネットワーク、署名情報、実機にアクセスできる。信頼できるプロジェクトと依頼だけを承認する。

専用ツールはバージョン確認、端末一覧、プロジェクトまたはワークスペースのスキーム一覧、iOS の Debug ビルド、指定端末へのアプリのインストールに対応する。標準の出力先は `.kh-derived/Build/Products/Debug-iphoneos/`。プロジェクトに署名チームが未設定の場合は、依頼文で「今回のビルドは team に ABCD123456 を指定」と伝える（実際の 10 桁のチーム ID に置き換える）。専用ツールは build のときだけ `DEVELOPMENT_TEAM` を渡す。プロジェクトファイルの編集やプロファイルの新規登録は行わない。署名証明書、プロビジョニング、iPhone のペアリング、開発者モードは Xcode と端末側で設定しておく。

## 固定ワークスペースでの起動（従来方式）

必要なソフトウェアは上記と同じ。以下は `~/k-hermes` に配置した場合の例。別の場所に置く場合は [khermes.workspace.toml](khermes.workspace.toml) の `workspace.roots` を変更する。

端末 A で Host を起動する。設定例では専用の作業ディレクトリ `demo` だけを登録する。

```bash
cd ~/k-hermes
cargo build --release --locked
mkdir -p -m 700 .khermes/bridge .khermes/demo
./target/release/khermes sandbox-check .khermes/demo &&
./target/release/khermes host .khermes/bridge --config khermes.workspace.toml
```

端末 B で Codex の対話画面を開く。

```bash
cd ~/k-hermes
./target/release/khermes chat .khermes/bridge
```

`demo` は作業先の選択名で、各コマンドは `.khermes/demo` を作業ディレクトリとして開始する。成果物は `primes.cpp` のように指定する。書き込み時に `mkdir demo` や `demo/primes.cpp` などの重複を検出すると、そのコマンドを実行せずに修正を促す。これはシェルの引数に直接書かれたパスに対する検査で、スクリプト内部で動的に生成するパスは対象外。

たとえば次のように依頼する。

> K-Hermes の demo で、素数を数える C++ プログラムを作成し、コンパイルして 100 万以下の素数の個数と実行時間を報告して。workspace_write を使用して。

端末 A の依頼内容を確認し、許可する場合は表示された `approve <ID>` を 60 秒以内に入力する。同じ会話で次のように続けられる。

> 前回のタスクを host_continue で続けて。上限を 200 万にして結果を比較して。

継続時は前回の指示と最終報告を新しい Host Codex に渡す。作業ファイルは同じディレクトリに残る。直前の Host Codex の全会話や実行中のプロセスは引き継がない。Host を再起動した場合は新しいタスクとして依頼する。

引数なしの `khermes` はインストール済みの共通設定を優先する。共通設定も共通 Host もない場合は従来の `.khermes/bridge` を使う。接続先は Host 側と揃える。通常の Codex CLI に手動で MCP 設定を追加する場合は後述の設定例を参照。既存の `agent` と `team` は固定試験専用。

## Main / Sub からの直接アクセスの制限

引数なしの起動と `khermes chat` では、[Codex の権限プロファイル](https://developers.openai.com/codex/permissions) で読み取り専用の設定を継承し、接続先の通信ディレクトリ全体を読み取り禁止にする。チャット側のシェルは権限昇格を要求できない。Host 端末での承認操作は従来どおり使える。

- 起動時に同じプロファイルを `codex sandbox` に渡し、ディレクトリ内容と `host.session` が見えないことを検査する。保護を確認できないときはチャットを開始しない。Codex CLI 0.180.0 で検証。旧式の `sandbox_mode` 設定との競合や、通信パスに含まれるワイルドカードに注意する。
- チャットは `mcp DIR --main-only` を使う。Codex が渡すスレッド情報でルートのユーザースレッドと確認できたときだけ Host に転送する。Sub にツール名が表示されても、機能照会を含むすべての呼び出しを拒否する。Sub の調査結果は Main に返してから Main が実機依頼を行う。実行用の `agent-mcp` も同じ検査を行う。
- 一般の MCP クライアント用の `mcp DIR` は Codex のスレッド情報がない場合も利用できるが、新規タスクの実行は手動承認になる。Codex から Sub の情報が付いた呼び出しは拒否する。CLI の `call` は従来のローカル管理用経路。
- この検査では Codex と stdio 接続を信頼する。同じ OS ユーザーがサンドボックスの外から直接 IPC を操作したり、独自クライアントでメタデータを作成したりする場合は保護の対象外。手動で MCP だけを登録した場合、チャット起動時のファイル保護は適用されない。

両機の `~/k-hermes` で `cargo build --release --locked` の後、`python3 -B tests/isolation_acceptance.py` を実行すると、一時 Host で起動前検査と MCP の許可・拒否を確認できる。`--live` を付けると Codex の利用量を消費し、Main と Sub が実際に機能照会を行う。GPU 負荷試験は実行しない。

## 自由な依頼の権限と結果

- `workspace.roots` は絶対パスまたは `~/` で始まるディレクトリの配列。末尾の名前が選択名になる。重複する名前、Host 実行ファイルや通信先を含むディレクトリは使えない。
- `permissions.workspace_read` は全依頼、`workspace_write` と `gpu` は明示した依頼に適用する。値は `allow`（自動）、`ask`（タスクごとに確認）、`deny`（拒否）。未指定は拒否。固定試験の許可リストは自由な依頼には適用しない。
- `host_capabilities` の `host_tasks` で作業先と権限を確認する。`host_task` で登録後、`host_status` で進捗を確認し、`host_result` で同じタスクの報告を取得する。`host_cancel` で中断できる。継続時は `host_continue` に成功したタスクの ID、別の request_id と新しい task を指定する。作業先や権限は変更できない。
- `succeeded` は Codex の正常終了、最終報告の存在、最後のコマンドの終了コード 0 を示す。目標の達成や中間コマンドの成功は報告と成果物で確認する。成果物は Host 側の作業ディレクトリに保存される。結果は最大 4000 文字。コマンドの標準出力・標準エラーはそれぞれ先頭 8192 バイトまでモデルに渡す。
- 自由な依頼の実行時間上限は `limits.timeout_sec`（最大 3600 秒）。起動中の Host 当たり同時実行 1 件。通信ディレクトリへの直接アクセスは信頼できるクライアントに限定する。

### 実行境界

Host Codex の組み込みシェルとサブエージェントを無効にし、専用 MCP の `run` がコマンドごとに隔離環境を作る。作業ファイルは相対パスで指定し、一時ファイルには `$TMPDIR` を使う。隔離に失敗した場合は実行を中止する。

- Linux では [Bubblewrap](https://github.com/containers/bubblewrap) で対象ディレクトリを `/work` にマウントする。`/tmp` は毎回空になる。ネットワークを分離し、GPU を要求した場合だけ KFD、レンダーノード、読み取り専用の sysfs を追加する。
- macOS では対象ディレクトリの実パスで `sandbox-exec` を起動する。[プロファイル](src/macos.sb) でネットワークを禁止し、システムと開発ツールの一部、作業先、専用の一時ディレクトリへのアクセスを許可する。作業先への書き込みは権限がある場合に限る。`HOME` と `TMPDIR` は毎回新しい一時ディレクトリを指す。設定用の Homebrew Python は作業コマンドの PATH には含まれない。OS 更新後は `khermes sandbox-check .` で起動を確認する。

承認の単位は依頼全体。許可した範囲で Host Codex が複数の任意コマンドを実行できる。秘密情報、ソケット、共有マウントを含まない専用ディレクトリを使う。書き込み許可には既存ファイルの変更と削除も含まれる。Codex の推論はネットワークを使い、指示やコマンド出力がモデルに送られる。Host と Main は同一 OS ユーザーを想定し、別ユーザーによる隔離、メモリ・ディスク使用量制限、NPU、ネットワーク許可の切り替えは未実装。

## この環境での動作確認

リポジトリのルートで `cargo build --release --locked` を実行後、次のコマンドで確認する。

```bash
./target/release/khermes capabilities
./target/release/khermes run cpu-smoke
./target/release/khermes codex-check
```

`cpu-smoke` は 1 から 100 万までの和が 500000500000 になることを確認する。経過時間はコンパイラの最適化に左右されるため、性能比較には使わない。

`codex-check` は一時的な CODEX_HOME で codex app-server を起動し、モデル一覧と一時スレッドの設定を照合する。期待値は gpt-6.3-astra、readOnly、networkAccess=false、approvalPolicy=never。推論やコマンド実行は依頼せずに終了する。設定が一致しても OS の隔離やアカウントの推論権限は保証できない。

macOS では通常の端末で `cargo test --locked macos_workspace_isolation -- --ignored` を実行すると、作業先の読み書き制限、ループバック通信の遮断、C++ のビルドと実行をまとめて検証できる。

### macOS の Metal 転送試験

macOS でのビルドには Command Line Tools が必要。`build.rs` が `src/metal.m` を Clang でコンパイルし、Metal と Foundation をリンクする。

`host_capabilities` の `metal` が `unverified` なら、既定のデバイスでコマンドキューの作成まで確認できたことを示す。`unavailable` の場合、`profiles` に `metal-copy` は含まれない。実際の転送を確認するには、Host 経由で `host_benchmark` に `profile=metal-copy` を指定するか、端末から直接次の単体試験を実行する。

```bash
./target/release/khermes run metal-copy
```

16 MiB の共有バッファを 2 個用意し、Metal の blit コマンドで 1 回ウォームアップしてから 32 回コピーする。各段階で GPU の完了と全バイトの一致を検査する。`elapsed_ns` は本計測のコマンド作成から完了待ちまでの時間で、照合時間は含まない。`copy_GB_s` はコピーしたバイト数をナノ秒で割った実効転送速度。合否はデータの一致と正常終了で決める。Linux の書き込み速度や推論 FPS とは直接比較できない。

### Linux の HIP 書き込み試験

```bash
./target/release/khermes run hip-benchmark
```

`/dev/kfd` の読み書き権限、対応する DRM デバイスと `/opt/rocm/lib/libamdhip64.so` が必要。既定の GPU で 16 MiB の領域をウォームアップ後に 32 回書き込み、同期後に全バイトを読み戻して検証する。fill_GB_s は書き込んだ合計バイト数を同期までの秒数と 10⁹ で割った値。読み戻し時間は含まない。

## Host の自動承認

既定ではすべての固定試験を手動承認する。単発試験で自動承認できるのは両 OS の `cpu-smoke` と Linux の `hip-benchmark`。macOS では許可リストの `hip-benchmark` を起動時に除外する。`metal-copy` は許可リストに指定できない。次の例は Linux で CPU と HIP を両方許可する。

```bash
mkdir -p -m 700 .khermes-ipc
./target/release/khermes host "$PWD/.khermes-ipc" --auto-approve cpu-smoke,hip-benchmark
```

CPU だけ自動承認する場合は `--auto-approve cpu-smoke` を使う。HIP は承認待ちになる。機能照会は常に承認不要。未知の名前、重複、ワイルドカードは起動時に拒否する。

設定を保存する場合は次の方法で起動する。TOML の解析には冒頭の OS 別の Python で標準ライブラリの `tomllib` を使う。

```bash
mkdir -p -m 700 .khermes-ipc
# 初回のみ。既存の設定は上書きしない
test -e khermes.toml || cp khermes.example.toml khermes.toml
./target/release/khermes host "$PWD/.khermes-ipc" --config "$PWD/khermes.toml"
```

[設定例](khermes.example.toml) の `approval.auto_approve` を編集し、Host を再起動すると反映される。空配列なら全試験を手動承認する。設定の自動探索は行わない。`--config` と `--auto-approve` は併用できない。`limits.max_concurrent` は 1 固定、`limits.timeout_sec` は実行時間の上限（固定試験は最大 600 秒、自由な依頼は最大 3600 秒）。上限を超える依頼は拒否する。`agent` と `team` は 30 秒を指定する。

通信ディレクトリにアクセスできるすべてのクライアントが許可済み試験を開始できる。信頼できる環境で使い、Host の実行ファイルと設定ファイルを保護する。停止は Host 端末で Ctrl+D。オプションを付けずに再起動すると手動承認に戻る。

設定は Host の起動ログと次のコマンドの `auto_approve` で確認できる。タスクの `approval` は `allowlist`、`workspace_policy` または `manual`。以下の手順で承認入力が必要なのは手動承認の場合だけ。

```bash
./target/release/khermes call "$PWD/.khermes-ipc" host_capabilities '{}'
```

## 通常チャットで Rust の開発を依頼する

更新済みの `khermes host` を起動し、別の端末で対象の Git リポジトリ直下から `khermes` を起動する。例として「double のオーバーフロー時に u32::MAX を返すようにし、境界値の結合テストを追加して」と依頼できる。ファイル名や人数の指定は不要。質問や調査、ビルドのみの依頼には従来の経路を使う。

1. チャットの Main が依頼を解釈し、対象の Rust 開発には `host_task` の `workspace_write` と `develop` を選ぶ。Host は読み書き権限を確認し、常に手動承認を求める。Git と worktree 操作は Host 権限で実行するため、信頼できるリポジトリに限る。
2. 起点は承認後の HEAD。ルートに `Cargo.toml` と `Cargo.lock` が必要。Main が追跡済みの `src/` と `tests/` の Rust ファイル名とシンボル一覧を使い、変更対象と参照用ファイルを選ぶ。選択したソース全文を Codex に送る。1ファイルなら Main の別の編集ターンで処理し、Sub は起動しない。2〜8ファイルなら各1体に分担する。無効な計画や9件以上の変更案は統合前に停止する。
3. テスト後にチャットで実行ディレクトリ、人数、統合コミット、成否を確認する。分担理由は `develop --board` の `plan` に残る。元のブランチへの取り込みは手動。自動開発の続きは対象の HEAD を確認して新規依頼する。GPU と Xcode の同時指定はできない。

明示的に自動分担を実行するには `khermes develop '変更内容'` を使う。この直接起動は従来どおりローカルで実行する。対象を手動指定する方法は次節を参照。

## Main と最大8体の Sub で開発し、自動検証する

K-Hermes のリポジトリ直下で使う。Python 3.9 以降、Git のコミット設定、ログイン済みの Codex CLI、Rust と Cargo の依存関係が必要。最初に `cargo build --release --locked` を実行する。

```sh
./target/release/khermes develop \
  'Request::valid のコミット形式判定を pub fn valid_commit(s: &str) -> bool に切り出す。テストは #[path="../src/contract.rs"] mod contract; で読み込み、大文字を拒否することを確認する' \
  src/contract.rs tests/commit_format.rs
```

- 手動指定する担当ファイルは `src/` と `tests/` の Rust ファイルを合計1〜8件指定する。既存ディレクトリへの新規作成も可能。参照専用ファイルは `--context src/validator.rs` のように追加する。
- 起点は実行時の HEAD。未コミットの変更は含めない。依頼と指定ファイルの全文を Codex に送るため、秘密情報は含めない。Main が分担と共通仕様を決めた後、ファイルごとに独立した `codex exec` を並列起動する。Sub ごとに同じ HEAD から専用の Git worktree を作る。シェルと再委任は無効で、Host MCP は登録しない。
- Main 側が各 Sub の回答を担当ファイルに適用し、差分と申し送りを実行ごとの SQLite 共有ボードに記録する。2体以上の場合は全員の初稿が揃った時点で、同じ投稿一覧を各 Sub に渡す。各 Sub は他の変更との整合性を見て、自分の担当だけを1回修正できる。モデル呼び出しは Main 1回と各 Sub 2回（単独の場合は1回）。随時のチャットや再割り当ては行わない。
- 各 Sub の確定版を個別にコミットし、全員が成功したら Main 側が親コミットと担当範囲を検査する。統合用 worktree で `git cherry-pick --no-commit` により1コミットにまとめ、各ファイルが担当者の確定版と一致することを確認する。Codex の読み取り専用プロファイルにビルド出力先の書き込み権限を加え、`cargo test --locked --offline` を実行する。失敗時は後続を中止する。生成コードはレビューし、信頼できるリポジトリで使う。
- 実機まで進める場合は起動時に `--gpu` を追加する。テスト合格後、別の端末から下記の差分を確認し、完全な統合コミット ID を入力する。新しい出力先でサンドボックス外のリリースビルドを行い、一時 Host で macOS は Metal、Linux は HIP を試験する。Host の承認は別途必要。証跡と再起動後の重複抑止も検査する。
- 起動時に表示する実行ディレクトリに `main/`、各 `sub-*/` の回答とログ、`test.log`、`report.json` を保存する。ログにはソースが含まれる。統合先は detached HEAD で、元のブランチへのマージや push は行わない。

```sh
RUN=target/develop-xxxxxxxx  # 表示された実行ディレクトリ
./target/release/khermes develop --board "$RUN"  # 実行中も照会可能
# --gpu の承認前または --keep-worktrees を指定した場合
git -C "$RUN/integration" show HEAD
# 自動整理後はプロジェクトのルートで実行
git show "refs/khermes/${RUN##*/}/integration"
./target/release/khermes develop --check "$RUN"
```

### 検証後の worktree 自動整理

通常チャットと `develop` のどちらでも、指定された検証がすべて合格すると、その実行で作った編集用・統合用 worktree を自動で外す。元のブランチ、過去の実行、他の worktree は変更しない。直接起動で作業ツリーを残す場合は `khermes develop --keep-worktrees '変更内容'` を使う。

- 整理前に全コミットをローカル Git の `refs/khermes/<実行ディレクトリ名>/` 以下に保存する。統合結果は `integration`、各担当は `sub-1` など、単独編集は `main-edit` で参照できる。保存に失敗した場合と試験に失敗した場合はすべての worktree を残す。
- ロック、ブランチへの切り替え、HEAD の変更、未コミットの変更、未追跡ファイル（無視対象を含む）がある worktree は残す。強制削除は行わない。整理結果は `report.json` と共有ボードの `cleanup` に記録する。ボード、ログ、実機試験の証跡は保持する。
- `--check` は合格記録と保存した統合コミットを照合する。統合用 worktree を残した場合はその HEAD と作業状態も確認する。取り込む場合は差分を確認してから `git merge --ff-only <完全なコミットID>` を実行する。
- `--board` は `board.sqlite3` の履歴を時系列の JSON Lines で表示する。`draft` は初稿と申し送り、`ready` は確定版、`testing` は統合後の検証開始、`passed` と `failed` は当時の結果を表す。

開発機能のオフライン回帰テストは `python3 -B tests/develop.py` で実行する。

## Main と Sub 2 個で実機試験を計画する

起動中の Host とログイン済みの Codex CLI を使う。端末 A で Host を起動し、端末 B から次のコマンドを実行する。Host の起動手順は次節を参照。現状の `team` は計画時に GPU 試験として HIP だけを案内する。次の例は Linux 用。macOS で Metal を測る場合は次節の `agent` を使う。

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
# 端末 B（プロジェクトのルートでビルドし、OS に合う依頼を一つ実行）
cargo build --profile agent --locked
# macOS
./target/agent/khermes agent "$PWD/.khermes-ipc" 'Metal のバッファコピー速度を測り、読み戻し結果も報告して'
# Linux
./target/agent/khermes agent "$PWD/.khermes-ipc" '実機のGPUでHIPの書き込み速度を測り、読み戻し結果も報告して'
```

端末 A に表示されたプロファイルと端末 B の依頼 ID を照合する。許可する場合は 60 秒以内に端末 A で `approve <タスクID>` を入力する。依頼を「実機の GPU アクセス可否だけ調べて」に変えると、機能照会だけを依頼できる。

推論の開始前に Host への接続を確認する。Host が停止している場合は先に端末 A を起動する。

モデルには引数なしの `host_capabilities`、`host_cpu_smoke`、OS 別に `host_hip_benchmark`（Linux）または `host_metal_copy`（macOS）を提示する。非対話モードで MCP 呼び出しを開始できるよう、この 3 ツールだけに [Codex のツール別設定](https://developers.openai.com/codex/config-reference/) で `approval_mode = "approve"` を起動時に指定する。実機での承認方法は Host の許可リストで決まる。測定は 1 回の起動につき 1 件まで。試験の登録、状態照会、結果検証は Rust 側が行う。MCP の待機上限は 125 秒、Codex 全体は 220 秒。待機が切れた場合は Host 側の状態を確認してから再試行する。

標準出力の JSON にはモデルによる説明 `agent_report` と実機の応答 `host` が含まれる。測定成否は `host.task` で確認する。機能照会だけなら `host.capabilities` が返る。モデルの説明文と数値の一致は自動判定しない。

`codex exec` は一時ディレクトリで read-only、シェルツール無効、サブエージェント無効の設定で実行する。個人の config.toml は読み込まず、認証は既存の Codex ログインを使用する。実行用バイナリは稼働中の Host と分けて `cargo build --profile agent --locked` で作成できる。

## 推論を使わず Codex app-server から GPU 試験を依頼する

実機とサンドボックスで同じ作業ディレクトリを共有する場合の手順。専用の通信ディレクトリを両方から読み書きできるようにする。ビルドを終えてから Host を起動し、実行中はバイナリを置き換えない。共有バイナリと通信ファイルを変更できる利用者を信頼できる開発環境でのみ使用する。

1. GPU を利用できる端末で、プロジェクトのルートから Host を起動する。

   ```bash
   mkdir -p -m 700 .khermes-ipc
   ./target/release/khermes host "$PWD/.khermes-ipc"
   ```

2. サンドボックス内の同じプロジェクトで次を実行する。新しい測定ごとに依頼 ID を変える。

   ```bash
   ./target/release/khermes codex-benchmark "$PWD/.khermes-ipc" "gpu-$(date +%s)"
   ```

3. 実機の Host 端末で依頼 ID、プロファイル、タスク ID を照合し、表示から 60 秒以内にその端末へ `approve <タスクID>` を入力する。拒否する場合は `deny <タスクID>` を入力する。

4. 依頼側は標準エラーに状態変化を表示し、成功時は標準出力の JSON に OS 別の速度（Linux は `task.result.fill_GB_s`、macOS は `task.result.copy_GB_s`）と `task.result.verified` を返す。承認期限切れ、拒否、検証失敗の場合は終了コードが非ゼロになる。待ち時間が上限に達してもタスクは自動で再登録しない。Host の状態は次で確認できる。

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

Codex から手動で登録する場合には次の設定例を使う。両パスは起動環境に合わせる。設定ファイルは自動変更しない。

```toml
[mcp_servers.khermes]
command = "/home/USER/k-hermes/target/release/khermes"
args = ["mcp", "/home/USER/.khermes-poc", "--main-only"]
```

MCP は stdio の JSON-RPC に対応する。上記の 2 ツールに加え、`host_capabilities`（引数なし）、`host_cancel`（task_id）、`host_benchmark`（request_id と OS 別の profile=hip-benchmark または metal-copy）を提供する。単発試験の timeout_sec は 1〜600 秒、既定値は 30 秒。同じ依頼 ID は同一 Host セッション内で重複排除する。上限は完了分を含め 1024 件。

Host は専用ディレクトリをロックし、起動ごとに新しいサブディレクトリで要求と応答を交換する。状態遷移は標準エラーに記録する。Ctrl+D で終了する。再起動後は旧セッションの依頼を再実行せず、結果も引き継がない。通信が切れた場合は再登録の前に Host 側の記録を確認する。

## 再ビルドとテスト

Rust 1.89 以降の安定版と Cargo を使用する。

```bash
cargo build --release --locked
cargo build --profile agent --locked
cargo test --release --locked
```

初回のビルドには依存クレートのキャッシュまたはネットワーク接続が必要。
