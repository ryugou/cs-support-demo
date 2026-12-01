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
- CS 本体と homesec advisor は、業務データを `VEGAPUNK_BEARER_TOKEN` の接続で読み書きし、権限を `CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN`（またはファイルを指す `CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN_FILE`）の接続で照合します。応答 API は `cs-support-agents` からエージェントを検索し、管理画面と MCP は `cs-support-access` から担当者の権限を検索します。照合側の登録簿は読み取り専用で開きます。照合用の資格情報を省略できるのは config の全 project が既存の `urtect`・`homesec` の場合だけで、このときは業務用の接続で照合します。新規エージェントのサービスは、照合用の資格情報が無い場合や業務用と同じ値の場合に起動しません。
- コマンドは `server/` で `cargo run --locked --bin manage_agents -- <サブコマンド>` として実行します。登録結果は JSON で出力します。応答トークンの平文は出ません。

## 2. 既存の urtect と homesec の引き継ぎ

通常の Cloud Run デプロイでは、サービスのイメージを更新する前に `bootstrap-existing-agents` ジョブが走ります。ジョブの接続先、VPC、実行アカウントは `verify-deploy` と同じです。

1. ジョブは vegapunk の `cs-support-agents` に運用者本人のユーザ（`user_id = 1`）を作り、`urtect` と `homesec` の所有者に設定します。既に運用者がいる場合はその ID を使います。既に所有者が割り当てられたエージェントでは、その割り当てを引き継ぎます。
2. ジョブは各 LINE アダプタの稼働中リビジョンが参照する Secret のバージョン番号から、そのリビジョンと同じ応答 API キーを受け取り、対応するエージェントにハッシュを登録します。本番の両窓口はバージョン番号を固定しています。`latest` のような可変の参照では起動済みのインスタンスが読み込んだ値を特定できないため、移行処理は参照があいまいな場合に停止します。両窓口は従来の URL、`project_id`、キーで応答 API を呼び出せます。
3. ジョブの成功後に、配備ワークフローが各サービスのイメージを更新します。ジョブが失敗した場合はライブトラフィックの切り替え前に止まります。途中失敗後も同じジョブを再実行できます。既に割り当てたハッシュや再発行後のトークンを初期値で上書きしません。

この初期登録はサインアップ前に実行できます。運用者本人の Google アカウントを後から同じ `user_id` に紐づけるには、`manage_agents register-owner --google-sub "$OPERATOR_GOOGLE_SUB" --role operator` を使います。管理画面と MCP を利用する権限は窓口ごとに `cs-support-access` に登録します。[Google 担当者の登録・変更・削除](../../specs/production-cs-mcp.md#google-担当者の登録変更削除)

## 2a. ログイン前の顧客の事前登録と Google ログインの紐づけ

顧客の Google ログインを待たずに、運用者が所有ユーザを決めた ID で登録できます。仮の `sub` は登録しません。

```sh
cargo run --locked --bin manage_agents -- register-customer --user-id 2 --display-name "golf hub"
```

- 出力の `change` は、新規作成で `created`、同じ ID・表示名・ロールで登録済みなら `unchanged` です。再実行しても重複や上書きは起きません。
- 同じ ID を別の表示名やロールで登録する要求、同じ表示名を別の ID で登録する要求、運用者用の ID `1` を指定した要求は、何も書かずに失敗します。ID は英数字とハイフンの 64 文字以内です。

顧客の Google ログインで検証した `sub` を確認した後で、同じ ID に紐づけます。

```sh
cargo run --locked --bin manage_agents -- bind-google-login --user-id 2 --google-sub "$CUSTOMER_GOOGLE_SUB"
```

- 出力の `change` は、紐づけた場合に `login_bound`、同じ `sub` が紐づき済みなら `unchanged` です。
- ほかの所有ユーザに紐づいた `sub`、別の `sub` に紐づいた所有ユーザ、未登録の ID への要求は失敗します。
- 紐づけだけでは管理画面と MCP の権限は付きません。窓口ごとの権限は `cs-support-access` に登録します。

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

運用者はエージェントごとに業務用の vegapunk サービストークンと Secret を新しく用意します。既存の `urtect` と `homesec` の二件は、この二つのスキーマに限定した `legacy-cs-vegapunk-business` を共用します。

1. エージェントを作成します。`project_id` はサーバが UUID v4 で発行します。指定する方法はありません。同じ所有ユーザ・表示名・種別・連携先で再実行すると、作成済みのエージェントを返します。同じ所有ユーザで同じ表示名の別種別のエージェントは作成できません。物理スキーマ名は発行した ID から `agent-<project_id>` として決まります。advisor の場合は、同じ所有者の CS Support エージェントを `--support-project-id` に指定します。

   ```sh
   cargo run --locked --bin manage_agents -- create-agent --owner-user-id "$OWNER_USER_ID" --kind cs_support --display-name "Shop A"
   ```

2. 同梱の管理画面を使う初版では、新しいサービスの config に `[[projects]]` を一件だけ置きます。新規エージェントは `project_id` と schema を書かず、`project_id_env` に環境変数名を書いて、出力された `project_id` をその環境変数でサービスに渡します。主スキーマは `agent-<project_id>` になります。営業時間、signal 語彙、NG 辞書、監査ログの保存先、取扱外の製品の問い合わせ先の案内（`[harness] out_of_scope_referral_text`、不要なら書かない）もその窓口用に設定します。受付時間が決まっていない窓口は `[api] business_hours_registered = false` を書き、`[api.business_hours]` を書きません。取次ルールと禁止領域は、窓口が必要とするものだけを `ingest_rules --schema "agent-$PROJECT_ID" --rules-file <ファイル>` でその窓口の主スキーマに投入します。明示の有人希望は共通の取次で扱うため、窓口のルールは不要です。ゴルフ用品の窓口の例は `server/config.marty.toml` で、`CS_SUPPORT_PROJECT_ID` を使い、窓口に固有のルールを持ちません。管理画面と MCP を提供しない窓口は、7 章の応答 API 専用の起動を使います。Advisor の場合は `[advisor] support_schema` を登録した連携先の主スキーマに合わせます。現行の Homesec Advisor には URTECT 固有の製品名と回答方針があるため、別ブランドで提供する際は応答内容の調整も必要です。
3. vegapunk で、登録した `agent-<project_id>` だけを許可するサービストークンを発行します。そのエージェント専用の Secret に保存し、対象サービスの `VEGAPUNK_BEARER_TOKEN` に割り当てます。別に、`cs-support-agents` と `cs-support-access` の読み取りだけを許可したトークンを用意し、`CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN` に割り当てます。どちらかが無い場合や二つが同じ値の場合、サービスは起動しません。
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

## 7. 応答 API 専用の起動

管理画面と MCP を提供しない窓口（例: `server/config.marty.toml`）は、応答 API とヘルスだけを公開する起動を使います。仕様は [応答 API 専用の起動](../../specs/production-cs-mcp.md#応答-api-専用の起動2026-12-01) です。

```sh
cs-support-mcp --config config.marty.toml --reply-only
```

| 環境変数 | 内容 |
| --- | --- |
| `CS_SUPPORT_PROJECT_ID` | `create-agent` が発行した `project_id`（config の `project_id_env`） |
| `VEGAPUNK_BEARER_TOKEN` または `VEGAPUNK_BEARER_TOKEN_FILE` | この窓口の主スキーマだけを許可した業務用トークン |
| `CS_SUPPORT_ACCESS_VEGAPUNK_BEARER_TOKEN` または `_FILE` | `cs-support-agents` と `cs-support-access` の読み取り専用トークン（業務用と別の値） |
| `CS_SUPPORT_LLM_API_KEY` | `[llm] enabled = true` のための API キー |
| `VEGAPUNK_ENDPOINT`、`BIND_ADDR` | 必要な場合だけ config の値を上書きします |

- `CS_SUPPORT_PUBLIC_DOMAIN`、Google OAuth のクライアント ID とシークレット、`CS_SUPPORT_OAUTH_SIGNING_KEY` は設定不要です。
- 監査ログ（config の `[harness] audit_log_path`）の保存先は、ほかの窓口と別の書き込み可能なパスにします。
- 起動後に `/livez` が 200、`POST /{project_id}/api/reply` が応答トークン無しで 401 を返し、`/admin` と `/{project_id}/mcp` が 404 を返すことを確認します。

### Cloud Run への反映

GitHub Actions のリポジトリ変数 `REPLY_AGENTS` に、応答 API を提供する窓口を JSON 配列で登録します。各要素の `name` は Cloud Run リソース名の接頭辞、`profile` はイメージに含めた `config.<profile>.toml` の名前、`project_id` は登録時に発行された UUID です。main のデプロイで各窓口の `<name>-reply` サービスを更新します。

窓口ごとに `run-<name>-agent` サービスアカウント、`<name>-vegapunk-business` と `<name>-vegapunk-access` の Secret、監査用バケット `<GCP_PROJECT_ID>-<name>-audit` を用意します。実行サービスにはこの2つの Secret、LLM 用 Secret、専用バケットの権限を与えます。初期登録やスキーマ変更に使う運用者の資格情報は運用ジョブで使います。既存の `urtect` と `homesec` は、この2つの業務スキーマだけを許可した資格情報を共有します。

外部サイトのバックエンドは[共通の公開応答 API](public-reply-api.md)を呼びます。先方には対象エージェントの応答トークンを渡します。

各窓口の内部サービスの ingress は internal です。共通 API や LINE のようにこれらを直接呼び出すサービスに、対象サービス単体の `roles/run.invoker` を与えます。サービス URL を audience とする ID トークンを `X-Serverless-Authorization`、その窓口の応答トークンを `Authorization` に、それぞれ Bearer 形式で渡します。

公開資料の取り込みでは、先に対象スキーマへ製品を登録します。次に、全言語の公開資料を一つの UTF-8 JSONL にまとめ、専用の業務用トークンで `ingest_site_pages --project-id "$PROJECT_ID" --pages-file "$PAGES_FILE"` を実行します。各行に `url`、`title`、`language`、`fetched_at`、`sections`（各項目は `heading` と `text`）を入れます。単一製品のページではページの `product_models` を指定します。複数製品を載せる一覧では、各商品の記載を別々の節にし、各節の `product_models` にその商品の登録済みの型番を指定します。ページに指定した型番は全節に、節に指定した型番はその節だけに紐づきます。結果の `complete` と読み戻した文書・節の件数を確認し、再度 `--dry-run` を付けて未処理の節が0件であることを確認します。
