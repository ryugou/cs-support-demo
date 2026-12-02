# サイトから共通の応答 API を使う

サイトのバックエンドから、共通の HTTPS サービスに `POST /v1/projects/{project_id}/reply` を送ります。既存のプロジェクト ID は `urtect` と `homesec` です。新しい窓口には登録時に発行された UUID を使います。運用者は次のコマンドで本番のベース URL を確認できます。

```sh
gcloud run services describe public-reply-api --region asia-northeast1 \
  --project sivira-cs-support --format='value(status.url)'
```

## サイトの実装

1. サイトのバックエンドの Secret Manager に、そのエージェントの応答トークンを保管します。ブラウザーには自社のチャット受付 URL を渡します。ブラウザーからの受付には、サイトに応じたログインまたはサーバー側セッション、送信元・CSRF の検査、利用者ごとの回数制限を適用してください。
2. バックエンドで利用者ごとにランダムな UUID v4 を割り当て、同じ利用者には同じ `end_user_id` を使います。その値と、その利用者の直前の `conversation_token` はサーバー側セッションから取り出します。利用者のメールアドレスや電話番号を送る必要はありません。
3. 1回の送信操作に対して UUID v4 を一つ発行し、`Idempotency-Key` ヘッダーに入れます。同じ送信の再試行では同じキーを使います。下の例は利用者の最初の質問です。

```http
POST /v1/projects/<project_id>/reply HTTP/1.1
Host: <public-api-host>
Authorization: Bearer <agent-token>
Idempotency-Key: <request-uuid-v4>
Content-Type: application/json

{"message":"商品のサイズを確認したいです。","end_user_id":"<user-uuid-v4>"}
```

成功時は HTTP 200 と `{"reply_text":"…","conversation_token":"…"}` が返ります。会話の続きでは、同じ利用者 ID と直前に受け取ったトークンを次の JSON に含め、次の送信操作用の新しい `Idempotency-Key` を付けます。会話ごとに1件ずつ送信してください。アドバイザは、該当する応答に `product_cards` や `quick_replies` も返します。画面に表示する回答はプレーンテキストとして描画してください。商品カードでは公開可能な HTTPS のリンクを使えます。画像は配信していないため、`image_url` は `null` です。

```json
{"message":"ドライバー用です。","end_user_id":"<user-uuid-v4>","conversation_token":"<previous-conversation-token>"}
```

会話トークンは24時間有効です。最後の質問から24時間を過ぎたときは新しい会話を開始します。トークンの改ざん、別の窓口や別利用者への流用は拒否されます。履歴や業務用の案件 ID は公開 API の入力に含められません。

## 受付とエラー

| HTTP | サイト側での扱い |
|---|---|
| 400・413・415 | フィールド、本文サイズ、JSON の Content-Type を確認してください。本文は128 KiB まで、質問は前後の空白を除いて1〜5,000文字です。 |
| 401 | 窓口の認証トークンを確認してください。再発行した場合はサイト側の Secret も更新してください。 |
| 403 | トークンに許可された窓口、またはその利用者の会話トークンを確認してください。 |
| 404・405 | プロジェクト、URL、HTTP メソッドを確認してください。 |
| 409 | 同じ送信、または同じ会話トークンからの送信を既に受け付けました。回答が届く前に二重送信した場合は、先に送ったリクエストの応答を使ってください。既に処理した回答を再配信する機能はありません。 |
| 429 | `Retry-After` の秒数だけ待ち、同じ送信キーで再試行してください。 |
| 502・503・504 | 接続先や回答生成の状態を確認してください。通信切断を含め、処理結果が不明な場合に新しいキーで自動再送すると、特に会話開始時に案件が二重に作られる可能性があります。 |

初期上限は窓口ごとに1分12件、UTC の1日300件です。生成前に予約し、以降の処理で障害が起きた場合も予約を保持します。公開サービスの再起動、新リビジョンへの切り替え、複数インスタンスからの同時送信でも、同じカウンターの世代を条件に予約します。認証エラーは窓口の生成枠を消費しません。認証照会自体と同時生成数にも上限があり、混雑時には 429 を返します。

認証照会の枠は窓口ごとに分け、直近に認証できたトークンには別枠を確保します。どちらの枠でも Punk Records の現在の登録を照合するため、再発行した直後から旧トークンは失効します。

## 運用

外部に公開するのは専用の Cloud Run サービス `public-reply-api` です。ブラウザーの Origin を伴う通信、クエリ文字列、重複した認証ヘッダーを拒否します。回答には `Cache-Control: no-store` を付けます。公開 API のログには本文・トークンを出力しません。各窓口はサポート対応のため、自身の業務スキーマに会話を保存します。本番の `_Default` ログシンクにはこのサービスの自動 HTTP リクエストログの除外を設定し、URL やクエリを保存しません。応答コード別の件数は Cloud Run の組み込み指標で確認できます。

公開サービスの専用サービスアカウントは、窓口の Cloud Run 呼び出し、自身の Secret、専用の利用件数バケットだけにアクセスします。Punk Records の資格情報は `cs-support-agents` の読み取り専用です。利用件数バケットは非公開とし、窓口ごとの件数と再送検出用のハッシュ・有効期限だけを記録します。公開サービスはユーザーが指定したホストやパスに転送せず、HTTP リダイレクトにも追従しません。

新規窓口は従来どおり `REPLY_AGENTS` に登録します。デプロイは登録したサービスの URL を Cloud Run から取得し、公開 API の呼び出し権限をそのサービス単体に付与します。窓口側でも元のトークンを再照合します。エージェントのトークン再発行は[既存の手順](agent-registry-and-reply-tokens.md)を使います。

公開サービスの会話鍵と登録情報の読み取り鍵はそれぞれ `public-api-conversation-key` と `public-api-registry-read` です。これらを更新する際は、新しい Secret バージョンを作り、[デプロイ定義](../../deploy/cloudrun/public_reply_api.sh)の参照を更新して反映します。新リビジョンへの切り替えを確認してから旧版を無効化します。会話鍵を切り替えた場合、サイトは古い会話トークンで 403 を受けた利用者の会話を新しく開始します。登録情報の読み取り鍵を切り替えた場合は、旧鍵を Punk Records でも失効させます。

## 訪問者向けチャットと利用数

各窓口の公開 URL をそのまま利用者に共有できます。ページを開くとその窓口専用の匿名セッションを発行します。相談を続けられるのは同じブラウザーの開いている画面です。会話をリセットするには「新しい相談」を選びます。公開 URL の閲覧には利用者のログインやリンク元の設定は不要です。

### 外観の変更

運用者は登録済みの窓口に対して次のジョブを実行します。タイトル、アクセント色、任意の HTTPS ロゴ画像をまとめて保存します。ロゴ URL を省略すると共通のチャットアイコンに戻ります。変更から最大 60 秒後にページを開き直すと新しい外観になります。

```sh
gcloud run jobs execute bootstrap-existing-agents \
  --project "$GCP_PROJECT_ID" --region "$RUN_REGION" \
  --args="set-chat-theme,--project-id,$AGENT_PROJECT_ID,--title,$CHAT_TITLE,--accent-color,$CHAT_ACCENT" --wait
```

ロゴを指定するときは同じ引数に `--logo-url,https://example.org/logo.png` を加えます。カンマを含む値を使う場合は gcloud のリスト区切り文字を変更してください。

### 日別集計

UI、LINE、公開 API が応答生成のために受け付けた発話を、窓口別に集計します。重複排除には受付 ID のハッシュを使用します。ページの閲覧、入力エラー、利用上限による拒否、LINE のスタンプや空の Webhook は件数に含まれません。受け付けた後に生成や配信が失敗した発話は受付数に含まれます。集計に質問本文、参照元 URL、LINE ユーザー ID は保存しません。

```sh
export REPLY_AGENTS="$(gh variable get REPLY_AGENTS)"
GCP_PROJECT_ID=sivira-cs-support bash deploy/cloudrun/reply_usage.sh YYYY-MM-DD
```

日付は UTC です。Cloud Monitoring の `logging.googleapis.com/user/agent_reply_accepted` でも `project_id` と `channel` ごとの受付イベントを確認できます。同じ日の再送をまとめる場合は上の日別集計を使います。各 UI の受付上限は 1 セッション毎分 5 件、1 窓口毎分 12 件・1 日 300 件です。公開 API には独立した利用枠があります。

### Marty Golf の LINE 開通

公式アカウントで Messaging API を有効にして、チャネルシークレットとチャネルアクセストークンをそれぞれ Secret Manager の `marty-line-channel-secret` と `marty-line-channel-access-token` に登録します。既存の応答トークンをそのまま使います。`Deploy Cloud Run` の手動操作 `marty-line` は両方の Secret が利用可能になってから、稼働中の Marty と同じイメージの `line_adapter` を起動します。Webhook URL に `https://marty-line-235108918288.asia-northeast1.run.app/line/webhook` を設定し、LINE Developers の検証と実際のトークで確認します。
