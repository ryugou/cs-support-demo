# 所有ユーザとエージェントの登録・応答 API トークンの運用手順

| 項目 | 内容 |
| --- | --- |
| 目的 | 所有ユーザとエージェントを登録し、応答 API（`POST /{project_id}/api/reply`）のエージェント別トークンを発行・再発行する手順を定めます |
| 読者 | vegapunk の書き込み権限を持つ運用者 |
| 正本の範囲 | 既存の 2 窓口の引き継ぎ、新規エージェントの作成、応答 API トークンの発行と再発行を扱います。[マルチテナント化の要件](../../specs/production-cs-mcp.md#マルチテナント化の要件2026-11-30) |
| 関連文書 | Google 担当者の登録は `specs/production-cs-mcp.md` の「Google 担当者の登録・変更・削除」、実装は `server/src/agent.rs` と `server/src/bin/manage_agents.rs` |

## 1. 前提

- `manage_agents` は vegapunk の `cs-support-agents` schema に書き込みます。書き込みできる vegapunk トークンを、環境変数 `VEGAPUNK_BEARER_TOKEN` またはファイル（`VEGAPUNK_BEARER_TOKEN_FILE`）で渡します。トークンを引数に書きません。
- 接続先は `VEGAPUNK_ENDPOINT` で指定します。
- 現行の CS 本体と homesec advisor は、業務データと同じ vegapunk クライアントで権限を照合します。応答 API は `cs-support-agents` からエージェントを検索し、管理画面と MCP は `cs-support-access` から担当者の権限を検索します。
- コマンドは `server/` で `cargo run --locked --bin manage_agents -- <サブコマンド>` として実行します。登録結果は JSON で出力します。応答トークンの平文は出ません。

## 2. 既存の urtect と homesec の引き継ぎ

通常の Cloud Run デプロイでは、サービスのイメージを更新する前に `bootstrap-existing-agents` ジョブが走ります。ジョブの接続先、VPC、実行アカウントは `verify-deploy` と同じです。

1. ジョブは vegapunk の `cs-support-agents` に運用者本人のユーザ（`user_id = 1`）を作り、`urtect` と `homesec` の所有者に設定します。既に運用者がいる場合はその ID を使います。既に所有者が割り当てられたエージェントでは、その割り当てを引き継ぎます。
2. ジョブは各 LINE アダプタの稼働中リビジョンが参照する Secret のバージョン番号から、そのリビジョンと同じ応答 API キーを受け取り、対応するエージェントにハッシュを登録します。本番の両窓口はバージョン番号を固定しています。`latest` のような可変の参照では起動済みのインスタンスが読み込んだ値を特定できないため、移行処理は参照があいまいな場合に停止します。両窓口は従来の URL、`project_id`、キーで応答 API を呼び出せます。
3. ジョブの成功後に、配備ワークフローが各サービスのイメージを更新します。ジョブが失敗した場合はライブトラフィックの切り替え前に止まります。途中失敗後も同じジョブを再実行できます。既に割り当てたハッシュや再発行後のトークンを初期値で上書きしません。

この初期登録はサインアップ前に実行できます。運用者本人の Google アカウントを後から同じ `user_id` に紐づけるには、`manage_agents register-owner --google-sub "$OPERATOR_GOOGLE_SUB" --role operator` を使います。管理画面と MCP を利用する権限は窓口ごとに `cs-support-access` に登録します。[Google 担当者の登録・変更・削除](../../specs/production-cs-mcp.md#google-担当者の登録変更削除)

## 3. トークンの発行と再発行

同じコマンドで初回発行と再発行を行います。`--output-file` には存在しないパスを指定します。保存先には運用者だけがアクセスできるディレクトリを用意します。CLI は所有者だけが読める（`0600`）新しいファイルを作ってトークンを書き込みます。既存のファイルやシンボリックリンクには書き込みません。

```sh
umask 077
cargo run --locked --bin manage_agents -- issue-token --project-id urtect --output-file "$TOKEN_DIR/urtect.token"
```

- 新しいトークンのハッシュを対象エージェントに保存した時点で、そのエージェントの旧トークンによる要求は 401 になります。
- 更新完了を確認できない場合、CLI はエラーを返し、指定したファイルを残します。応答が途切れる前に DB が更新済みの場合があります。書き込み経路が復旧したら、別の新規ファイルへ再発行し、成功を確認したトークンを連携先に設定します。
- `LINE_TOKEN_SECRET` には対象の LINE アダプタ用の secret 名を設定します。発行したトークンを新しいバージョンとして登録し、登録が成功したらファイルを削除します。

  ```sh
  gcloud secrets versions add "$LINE_TOKEN_SECRET" --data-file="$TOKEN_DIR/urtect.token" &&
    rm "$TOKEN_DIR/urtect.token"
  ```

- 再発行時は、LINE アダプタの `CS_ANSWER_API_KEY` が参照する Secret のバージョンを新しい番号に更新し、そのリビジョンに切り替えます。Web サイトのバックエンドにも再発行した値を設定します。更新前のキーで送った要求は 401 になります。

## 4. 既存の窓口の確認

本番で確認した参照先は、`urtect` の LINE アダプタが `cs-support-answer-api-key:1`、`homesec` が `homesec-answer-api-key:1` です。初期登録ではこの二つを引き継ぎます。Cloud Run サービスの `VEGAPUNK_BEARER_TOKEN` は vegapunk に接続する際に使います。[vegapunk API のスキーマ別認可](../../specs/production-cs-mcp.md#vegapunk-api-のスキーマ別認可)

通常の配備後は各 LINE 窓口から応答を確認します。API の検証では、既存の `case_id` と対応する窓口のキーを使うと同じ案件で応答し、相手の窓口へそのキーを送ると 403 になることを確認します。LINE アダプタのプロセス内に保持する会話セッションは、従来どおりインスタンスの寿命に依存します。

## 5. 新規エージェントの作成

運用者はエージェントごとに業務用の vegapunk サービストークンと Secret を新しく用意します。既存の `vegapunk-bearer-token` を共用する例外は `urtect` と `homesec` の二件だけです。

1. エージェントを作成します。`project_id` はサーバが UUID v4 で発行します。指定する方法はありません。物理スキーマ名は発行した ID から `agent-<project_id>` として決まります。advisor の場合は、同じ所有者の CS Support エージェントを `--support-project-id` に指定します。

   ```sh
   cargo run --locked --bin manage_agents -- create-agent --owner-user-id "$OWNER_USER_ID" --kind cs_support --display-name "Shop A"
   ```

2. 同梱の管理画面を使う初版では、新しいサービスの config に、出力された `project_id` と schema を `[[projects]]` 一件として設定します。営業時間、辞書、監査ログの保存先もその窓口用に設定します。Advisor の場合は `[advisor] support_schema` を登録した連携先の主スキーマに合わせます。現行の Homesec Advisor には URTECT 固有の製品名と回答方針があるため、別ブランドで提供する際は応答内容の調整も必要です。
3. vegapunk で、登録した `agent-<project_id>` だけを許可するサービストークンを発行します。そのエージェント専用の Secret に保存し、対象サービスの `VEGAPUNK_BEARER_TOKEN` に割り当てます。現行版は権限の照合にも同じクライアントを使うため、この構成で稼働させるには、`cs-support-agents` と `cs-support-access` を読み取り専用で照合する経路の実装が必要です。
4. CS の資料投入では対象スキーマを指定します。新規 Advisor の材料は、そのエージェントを含む設定を使い、`ingest_homesec --config "$ADVISOR_CONFIG" --project-id "$PROJECT_ID" --materials-file "$MATERIALS_FILE"` で投入します。
5. 提供前に、新規トークンで自分の主スキーマを検索でき、ほかのエージェントの主スキーマの検索が `PERMISSION_DENIED` になることを確認します。既存二件の共用トークンを含むほかの業務用トークンについても、新規の主スキーマが許可範囲外であることを確認します。
6. 3 章の手順で対象エージェントの応答 API トークンを発行し、LINE アダプタや Web バックエンドに設定してデプロイします。

## 6. 応答 API の判定

| 状況 | 応答 |
| --- | --- |
| トークンの欠落・不正・未登録・再発行で失効したキー | 401 |
| 別のエージェントの有効なトークン（同じ所有者でも同じ） | 403 |
| advisor の連携先が同じ所有者の CS Support でない、または提供中の schema と違う | 403 |
| トークンは有効だが、このサービスの config にその project がない | 404 |
| `cs-support-agents` の読み取り障害・エージェントの記録の不正・config との不一致 | 503 |

いずれの場合も、案件・会話・業務知識の読み書きと応答生成の前に止まります。
