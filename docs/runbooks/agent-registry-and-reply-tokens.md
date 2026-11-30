# エージェント名簿と応答 API トークンの運用手順

| 項目 | 内容 |
| --- | --- |
| 目的 | 所有ユーザとエージェントを登録し、応答 API（`POST /{project_id}/api/reply`）のエージェント別トークンを発行・再発行する手順を定めます |
| 読者 | vegapunk の書き込み権限を持つ運用者 |
| 正本の範囲 | 名簿の初期化、旧 2 窓口の取り込み、新規エージェントの作成、トークンの発行・再発行、共通鍵からの切り替え手順です。要件は [`../../specs/production-cs-mcp.md`](../../specs/production-cs-mcp.md) の「マルチテナント化の要件」と「初版の実装」を正本とします |
| 関連文書 | Google 担当者の登録は `specs/production-cs-mcp.md` の「Google 担当者の登録・変更・削除」、実装は `server/src/agent.rs` と `server/src/bin/manage_agents.rs` |

## 1. 前提

- `manage_agents` は vegapunk の `cs-support-agents` schema に書き込みます。書き込みできる vegapunk トークンを、環境変数 `VEGAPUNK_BEARER_TOKEN` またはファイル（`VEGAPUNK_BEARER_TOKEN_FILE`）で渡します。トークンを引数に書きません。
- 接続先は `VEGAPUNK_ENDPOINT` で指定します。
- CS 本体と homesec advisor の実行用 vegapunk トークンには、`cs-support-agents` の `QueryNodes` 権限が必要です。
- コマンドは `server/` で `cargo run --locked --bin manage_agents -- <サブコマンド>` として実行します。登録結果は JSON で出力します。応答トークンの平文は出ません。

## 2. 初回の準備（一度だけ）

1. 名簿の schema を登録します。

   ```sh
   cargo run --locked --bin manage_agents -- register-schema
   ```

2. 運用者本人を所有ユーザとして登録します。`--google-sub` には、本人の Google ログインで検証した `sub` を使います。出力された `user_id` を控えます。運用者は一人だけ登録できます。

   ```sh
   cargo run --locked --bin manage_agents -- register-owner --google-sub "$OPERATOR_GOOGLE_SUB" --role operator
   ```

3. 旧 2 窓口を取り込みます。`homesec` は連携先の `urtect` を先に取り込む必要があります。どちらも運用者の所有になり、`project_id`・schema・案件 ID は変わりません。

   ```sh
   cargo run --locked --bin manage_agents -- import-legacy-agent --project-id urtect
   cargo run --locked --bin manage_agents -- import-legacy-agent --project-id homesec
   ```

4. 管理画面と MCP を利用するため、`specs/production-cs-mcp.md` の「Google 担当者の登録・変更・削除」に従い、運用者本人の Google 主体を `urtect` と `homesec` の担当者として登録します。初版の公開前に、両窓口の担当者名簿で権限を持つのが本人だけであることを確認します。

## 3. トークンの発行と再発行

同じコマンドで初回発行と再発行を行います。`--output-file` には存在しないパスを指定します。保存先には運用者だけがアクセスできるディレクトリを用意します。CLI は所有者だけが読める（`0600`）新しいファイルを作ってトークンを書き込みます。既存のファイルやシンボリックリンクには書き込みません。

```sh
umask 077
cargo run --locked --bin manage_agents -- issue-token --project-id urtect --output-file "$TOKEN_DIR/urtect.token"
```

- 名簿の更新が完了した時点で、そのエージェントの旧トークンは使えなくなります（401）。ほかのエージェントのトークンは変わりません。
- 更新完了を確認できない場合、CLI はエラーを返し、指定したファイルを残します。応答が途切れる前に DB が更新済みの場合があります。書き込み経路が復旧したら、別の新規ファイルへ再発行し、成功を確認したトークンを連携先に設定します。
- `LINE_TOKEN_SECRET` には対象の LINE アダプタ用の secret 名を設定します。発行したトークンを新しいバージョンとして登録し、登録が成功したらファイルを削除します。

  ```sh
  gcloud secrets versions add "$LINE_TOKEN_SECRET" --data-file="$TOKEN_DIR/urtect.token" &&
    rm "$TOKEN_DIR/urtect.token"
  ```

- LINE アダプタ（`CS_ANSWER_API_KEY`）と Web サイトのバックエンドは、新しいバージョンを読み込むまで旧トークンで 401 を受けます。再発行の直後に各呼び出し元を再起動します。

## 4. 共通鍵からの切り替え

本番切り替え前に、[DB の権限要件](../../specs/production-cs-mcp.md#エージェントの実行環境と-db-の権限)を検証環境で満たす必要があります。現行の配備手順は vegapunk の資格情報を共用しており、この条件は未達です。以下は DB 側の分離と製品サポート連携の検証後に行う、応答 API の切り替え手順です。

この版の応答 API は `CS_SUPPORT_ANSWER_API_KEY` を読みません。共通鍵による要求は 401 です。

1. 2 章と 3 章を実施し、`urtect` と `homesec` のトークンを LINE アダプタ用 secret の新しいバージョンとして登録します（稼働中の旧サーバには影響しません）。
2. CS 本体と homesec advisor を新しい版に更新します。
3. 直後に `cs-support-line` と `homesec-line` を再起動し、新しい secret のバージョンを読み込ませます。2 と 3 の間の LINE の要求は 401 になり、LINE アダプタは既定の代替文を返します。再起動でメモリ内のセッションが消えるため、進行中の相談で次のメッセージが新しい案件として扱われる場合があります。DB に保存済みの案件は残ります。
4. 各 LINE 窓口から 1 件ずつ送信し、200 になることを確認します。CS のトークンを `homesec` 側へ、homesec のトークンを `urtect` 側へ送ると 403 になることも確認します。
5. 確認後、両サーバの `CS_SUPPORT_ANSWER_API_KEY` の注入を外し、使用を終了した旧バージョンだけを無効化します。LINE が参照する新バージョンは有効に保ちます。

## 5. 新規エージェントの作成

1. エージェントを作成します。`project_id` はサーバが UUID v4 で発行します。指定する方法はありません。物理スキーマ名は発行した ID から `agent-<project_id>` として決まります。advisor の場合は、同じ所有者の CS Support エージェントを `--support-project-id` に指定します。

   ```sh
   cargo run --locked --bin manage_agents -- create-agent --owner-user-id "$OWNER_USER_ID" --kind cs_support --display-name "Shop A"
   ```

2. 同梱の管理画面を使う初版では、新しいサービスの config に、出力された `project_id` と schema を `[[projects]]` 一件として設定します。営業時間、辞書、監査ログの保存先もその窓口用に設定します。Advisor の場合は `[advisor] support_schema` を登録した連携先の主スキーマに合わせます。現行の Homesec Advisor には URTECT 固有の製品名と回答方針があるため、別ブランドで提供する際は応答内容の調整も必要です。
3. CS の資料投入では対象スキーマを指定します。新規 Advisor の材料は、そのエージェントを含む設定を使い、`ingest_homesec --config "$ADVISOR_CONFIG" --project-id "$PROJECT_ID" --materials-file "$MATERIALS_FILE"` で投入します。
4. 3 章の手順で対象エージェントのトークンを発行し、サービスと呼び出し元に設定を反映してデプロイします。

## 6. 応答 API の判定

| 状況 | 応答 |
| --- | --- |
| トークンの欠落・形式不正・未登録・再発行済み、共通鍵 | 401 |
| 別のエージェントの有効なトークン（同じ所有者でも同じ） | 403 |
| advisor の連携先が同じ所有者の CS Support でない、または提供中の schema と違う | 403 |
| トークンは有効だが、このサービスの config にその project がない | 404 |
| 名簿の読み取り障害・記録の不正・config との不一致 | 503 |

いずれの場合も、案件・会話・業務知識の読み書きと応答生成の前に止まります。
