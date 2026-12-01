# Production CS MCP

この文書は、これから新規に設計・実装する Production CS MCP の source of truth である。

この文書は会話履歴より優先する。Production CS MCP に関する議論・設計・実装判断を始める前に必ず本書を読み、会話で結論が更新された場合は同じターンで本書も更新する。

> 改訂メモ: 初版は「同じシチュエーションを想定して書かせた草案」であり、正解ではなかった。とくにエスカレーションの本質を権限・情報量・法務に寄せていた点が誤りだった。本版では、エスカレーションを「結果の重大性に基づく判定」として捉え直し、判定全体を 3 層構造に再設計した。あわせて「ハーネス」の定義、「LLM に判断させない」の粒度、`evidence_sufficient` の定義を修正した。

## 目的

Production CS MCP は、コールセンター業務で日本語問い合わせ対応を行う担当者を支援する CS domain MCP である。

単なるマニュアル検索ではなく、次の 3 課題をプロダクション要件として解決する。

1. ノウハウの蓄積（使うほど射程が広がる学習ループ）
2. 権限管理（actor ごとのアクセス制御）
3. 確実なエスカレーション（答えてはいけない質問を確実に人へ回す）

この 3 課題を満たさない状態は、本フェーズでは完成とみなさない。

## マルチテナント化の要件（2026-11-30）

この要件でいうテナントは、エージェントを所有するユーザです。一人のユーザが複数の CS エージェントを所有できます。各エージェントは一つの相談窓口を提供し、案件・会話・業務知識を自身の主スキーマに格納します。S1-9 (b) の「tenant は schema で表す」は Step 1 の実装を記述しています。

DB では各エージェントに一人の所有ユーザを記録し、各エージェントに専用の主スキーマを一つ割り当てます。初期状態の所有ユーザは運用者本人の一件で、既存の両エージェントがそのユーザを参照します。後日エージェントを引き渡すときは、そのエージェントの所有ユーザを更新します。

| 初版の所有者 | 相談窓口 | 既存の project_id | 引き継ぐ主スキーマ |
| --- | --- | --- | --- |
| 運用者本人 | CS Support | `urtect` | `urtect` |
| 運用者本人 | Homesec Advisor | `homesec` | `homesec` |

### project_id の発行

既存の二つのエージェントは `project_id` としてそれぞれ `urtect` と `homesec` を引き続き使います。新規エージェントの作成時だけ、サーバがランダムな `project_id`（UUID v4）を一度発行し、DB に一意に保存します。新規作成時にユーザが `project_id` を指定した要求は拒否します。表示名や所有ユーザが変わっても ID は維持します。

既存のスキーマ名と案件 ID を維持し、両窓口で移行前の相談を継続できるようにします。Homesec Advisor が製品サポートを引き受ける際は、従来どおり CS Support のマニュアルと判定処理を使います。

### 初版の利用者と運用

初版のテナントは運用者本人一人です。既存の二つのエージェントも、初版で追加するエージェントも、すべて本人が直接所有します。既存二件に所有者を割り当てる際は、ログイン前でも初期の所有ユーザを用意できます。管理画面・管理 API・MCP から業務データを閲覧・管理する権限は、別途登録した本人の Google の主体 ID（`sub`）で確認します。顧客が LINE から相談する際は、既存の返信 API 経由でその窓口を利用します。

運用者がエージェントを用意し、対象の主スキーマへ資料を投入します。初版に公開サインアップや招待画面は設けません。将来、エージェント単位で所有者を変更できるように、スキーマ名や案件 ID は所有者から独立させます。

### LINE と Web サイトからの利用

既存の LINE アダプタは、連携先エージェントの応答生成 API（`POST /{project_id}/api/reply`）を呼び出します。Web サイトから同じエージェントを使う場合も、そのエージェントと主スキーマを共用します。サイトの訪問者が相談するために、所有ユーザとしてサインアップする必要はありません。

Web 連携の設計案では、ブラウザから送られたメッセージをサイトのバックエンドが受け、許可されたエージェントの応答生成 API に転送します。サイト側の呼び出し資格情報はサーバで管理し、応答生成 API 側でも利用可能なエージェントを制限します。サイトのバックエンドは、訪問者のセッションと対象エージェントに対応する `case_id` と会話履歴を保持し、続きのメッセージに添えます。

### 応答 API のトークンと権限

サーバはエージェントごとに、そのエージェントの応答 API だけを呼び出せる秘密の API トークンを発行します。有効なトークンは各エージェントにつき一つです。同じエージェントを使う LINE アダプタと Web サイトのバックエンドは、そのトークンをサーバ側で保持し、`Authorization: Bearer` ヘッダで渡します。発行側は照合用のハッシュを対象の `project_id` に結び付けて保存します。

応答 API は要求ごとに有効なトークンを照合し、対象の `project_id` と操作が一致した場合に限り、対応するスキーマで処理を開始します。トークンの欠落・不正・失効は 401、別エージェントに対する有効なトークンは 403 とし、案件の読み書きや応答生成は行いません。同じユーザが両方を所有していても同じ規則を適用します。管理 API・MCP の担当者権限は別途確認します。

初版では運用者が対象エージェントのトークンを再登録します。管理画面の提供後は、ログインした所有者が自分のエージェントのトークンを再発行できます。どちらの経路でも、対象の `project_id` を維持したままトークンを一度の更新で差し替え、更新完了後の要求では新しいトークンだけを受け付けます。エージェントを引き渡す際にも、そのエージェントの旧トークンを失効させ、新所有者用に発行します。

本番の LINE アダプタは、CS Support が `cs-support-answer-api-key`、Homesec Advisor が `homesec-answer-api-key` を使っています。通常のデプロイで新しいサーバにトラフィックを流す前に、各アダプタが使っているキーのハッシュを対応する `project_id` に登録します。各窓口は従来の URL とキーをそのまま使えます。

### vegapunk API のスキーマ別認可

CS Support と Homesec Advisor は vegapunk API 経由で業務データを読み書きします。vegapunk はサービストークンに登録したスキーマとロールで各要求を認可します。`urtect` だけを許可したトークンで `homesec` を検索したりノードを更新したりすると、vegapunk API は `PERMISSION_DENIED` を返します。[検索の認可テスト](https://github.com/SIVIRA/vegapunk/blob/a90f1d87f1e8a5af018320e1b3954e44f05b3c77/tests/scope_test.rs#L89-L125)・[更新の認可テスト](https://github.com/SIVIRA/vegapunk/blob/a90f1d87f1e8a5af018320e1b3954e44f05b3c77/tests/scope_test.rs#L1265-L1312)

新規エージェントには、所有者や種別が同じでも、業務データ用の vegapunk サービストークンをエージェントごとに発行します。許可するスキーマは、そのエージェントに割り当てた主スキーマ一つです。トークンはエージェント専用の Secret に保存し、各実行サービスが取得できる業務用トークンを自身のものに限ります。権限を照合するサービスには `cs-support-agents` と `cs-support-access` の読み取りだけを許可し、登録やトークン再発行は運用者が行います。

既存の `urtect` と `homesec` の二件に限り、当面は両者で vegapunk 接続用トークンを共用します。新規エージェントを追加するときは、その主スキーマを既存二件の共用トークンからも操作できないことを確認します。LINE・Web から使う応答 API トークンは、既存二件を含めてエージェント単位で発行します。

本番の Cloud Run リビジョン `cs-support-mcp-00072-q9q` と `homesec-advisor-00042-6w6` は、どちらも `VEGAPUNK_BEARER_TOKEN` に同じ Secret `vegapunk-bearer-token` の `latest` を指定しています。この設定から、トークンに許可されているスキーマは特定できません。現行の Homesec Advisor は製品サポート連携でも同じ vegapunk クライアントを使うため、この経路は連携先の `urtect` に対する権限を必要とします。

### 利用規約が整った後の引き渡しと招待

1. 顧客が自分のアカウントでサインアップします。登録しただけでは既存の窓口へのアクセス権は付きません。
2. 運用者が登録済みユーザと引き渡すエージェントを選び、そのエージェントの所有者を変更します。選ばなかったエージェントは運用者が引き続き所有します。明示した連携先があるエージェントは、一緒に移すか、移す前に連携を解消します。
3. 引き渡し後は、新所有者が従来の案件・会話履歴・業務知識を引き継ぎます。物理スキーマと案件 ID、過去の操作の監査記録は維持します。旧所有者の所有に由来する権限は引き渡し時に終了します。運用者が引き続き支援する場合は、対象エージェントに明示して権限を付与します。
4. 将来は所有者がエージェントを作成し、マニュアル・FAQ・取次ルールなどをそのエージェントに登録して、自社の資料と方針に沿った回答を提供できるようにします。所有者はエージェント単位で別のユーザを招待できるようにします。たとえば Homesec Advisor に招待されたユーザが、自分のアカウントで同窓口の案件を扱えても、CS Support の案件一覧にはアクセスできません。

### 受け入れ条件

1. 初版では、事前登録した運用者本人が既存の二つの窓口と新しく追加した窓口を管理できます。公開サインアップの提供後は、新規ユーザが割り当てられた窓口を引き継ぎ、自分の窓口を複数作成できます。
2. 同じ名前の窓口や同じ案件 ID が二つのテナントにあっても、検索結果・会話履歴・案件更新・管理画面の表示をテナント間で分離します。データ投入は対象窓口の主スキーマに書き込みます。同じ物理スキーマを別テナントの窓口に割り当てようとした場合は、登録を拒否します。
3. サーバは、認証した担当者または呼び出し元サービスが対象窓口を利用できることを、業務データを読み書きする前に確認します。所有者を変更した場合は、新所有者が引き継いだ窓口だけを利用でき、旧所有者の権限がその窓口について取り消されたことを確認します。
4. 窓口間の連携は、同じ所有者の窓口のうち明示した相手に限ります。所有者を変更しても、以前の所有者の窓口に処理が流れないことを確認します。
5. 既存二件の取り込み後も、それぞれの LINE アダプタが従来のキーで従来の URL を呼び、同じ `case_id` の相談を継続できます。相手の API への要求が業務データへのアクセス前に 403 になることを両方向で確認します。
6. CS Support のトークンを再発行した直後から、LINE と Web のどちらも旧トークンでは 401 になり、新トークンでは同じ `project_id` で応答を受け取れます。Homesec Advisor は引き続き自身のトークンで利用できます。管理画面では、所有権のないエージェントへの再発行要求を拒否します。
7. 新規エージェントの業務用 vegapunk トークンで自身の主スキーマを検索でき、ほかのエージェントの主スキーマの検索は `PERMISSION_DENIED` になります。逆方向でも、ほかの業務用トークンで新規エージェントの主スキーマを検索すると拒否されます。

現行の `main` では、Google 認証を通った担当者に、そのサービスに設定した全スキーマを許可しています。初版の利用を開始する条件は、事前登録した本人が両窓口にアクセスでき、未登録のアカウントによる業務データの閲覧・更新が拒否されることです。

### 初版の実装（2026-11-30）

所有ユーザとエージェントは vegapunk の `cs-support-agents` schema（`schema/cs-support-agents.yml`）に保存します。運用者は `manage_agents` CLI から登録やトークンの再発行を行います。[運用手順](../docs/runbooks/agent-registry-and-reply-tokens.md)

- `OwnerUser` は `user_id` と `role`（`operator` または `customer`）を持ちます。初期登録が作成する運用者の ID は `1` です。既に運用者がいる場合はその ID を使います。Google の主体を登録する場合の `google_actor_id`（`google-sub:<sub>`）は所有ユーザ間で一意で、`operator` は一人だけです。
- `Agent` は `project_id`、`owner_user_id`、`schema`、`kind`（`cs_support` または `advisor`）、`display_name`、advisor だけが持つ `support_project_id`、発行済みの場合の `token_hash` を一つのノードに持ちます。ノード ID は `project_id` から決まります。
- 新規作成では、サーバが `project_id` を UUID v4 で発行します。CLI には `project_id` を指定する引数がありません。主スキーマ名は `agent-<project_id>` として割り当てます。異なるエージェントが同時に作成されても、同じ物理スキーマ名を指定して共有することはできません。所有ユーザが未登録の場合も拒否します。
- 初回の `bootstrap-existing-agents` は表の ID・schema・種別と `homesec` の連携先 `urtect` を使い、既存二件を運用者の所有として登録します。既に設定した所有者と応答キーは再実行後も維持します。
- advisor の連携先は、同じ所有者の `cs_support` エージェントに限ります。登録時と応答 API の各要求で照合し、要求時は連携先の schema がサービスに設定した `support_schema` と一致することも確認します。
- 新たに発行する応答トークンは `csat_` に続く 32 バイトの OS 乱数（base64url）です。既存二件のキーも新しいトークンも、各エージェントには SHA-256 のハッシュだけを保存します。発行・再発行はエージェントノードの `token_hash` を一回の更新で置き換えるため、有効なトークンは常に一つで、旧トークンは更新完了後に 401 になります。ほかのエージェントのノードは変更しません。新たに発行する平文は運用者が指定した新規ファイル（`0600`、既存ファイル・シンボリックリンクは拒否）にだけ書き出します。書き込み結果が通信障害で不明な場合は、運用者用ファイルを保持してエラーを返します。
- 応答 API は、トークンのハッシュでエージェントを検索し、パスの `project_id` と一致しなければ 403 を返します。続いて、サービスの config に同じ `project_id` があり、schema と種別が `cs-support-agents` の登録内容と一致することを確認します。不在は 404、不一致は 503 です。認可が成功してから案件の読み書きと応答生成を行います。
- 応答 API のサービス主体（`ServicePrincipal`）と、管理 API・MCP の担当者照合（`cs-support-access`）は変更していません。

初版で残す事項は次のとおりです。

- 既存の `urtect` と `homesec` の vegapunk 接続用トークンは後続作業で分けます。移行時は Homesec Advisor の製品サポート連携が継続できることを確認します。
- 提供する `project_id` と schema の対応は、各サービスの config `[[projects]]` にも残ります。`cs-support-agents` と config の不一致は 503 で検出します。MCP・管理 API・応答 API の提供先を DB から読む移行は後段で行います。新規エージェントを提供するには、config への追加とデプロイが必要です。
- vegapunk に条件付き書き込みが無いため、所有ユーザの `google_actor_id` の一意性と運用者の唯一性は、書き込み前の照会で確認します。初版の所有ユーザ登録は一人の運用者が順に実行します。
- 所有者の変更（引き渡し）、トークンの失効だけを行う操作、登録した所有ユーザとエージェントの一覧表示、管理画面からの再発行、公開サインアップ、Web 連携は未実装です。

## 絶対前提

`cs-support-mcp` は AuthN / AuthZ Harness を内包する CS domain MCP とする。

これは候補ではなく前提である。LLM client と MCP の間に任意の外部 Harness を置き、その外部 Harness だけに認可・回答可否・エスカレーションを任せる設計は採用しない。

MCP は CS 業務境界そのものであり、以下を自分の責務として持つ。

- 認証済み actor の確定
- actor の権限・所属・担当範囲の解決
- deterministic な access scope 算出
- vegapunk / PunkRecord への query scope 強制
- 回答可能性の判定
- エスカレーション要否の判定
- 監査記録
- ノウハウ記録

LLM client は判断主体ではない。

ただし「LLM は判断しない」を全工程に課すのは誤りだった。**「判断（最終決定）」と「抽出（入力生成）」を分ける。**

- **抽出（自然文を読む）= LLM 可**: 質問にどんな条件 / signal が含まれるか、取得した根拠が質問に直接対応するか、を読み取る。
- **判断（結論を出す）= MCP 内 Harness（Rust）が独占**: 権限可否、scope 決定、回答可否、エスカレーション要否、ルーティング先。ここに LLM を介在させない。

LLM が出すのは「decide() への入力データ」であって結論ではない。この分離が守られる限り、抽出を LLM が担っても判定の確実性は壊れない。

### 用語定義（2026-07-13 確定）

本プロジェクトでは以下の用語を使う。業界で「agent」の定義が割れているため、ここで固定する。

- **エージェント（= LLM コンポーネント）**: 入出力形式が固定され、出力はコードで検証され、**制御フローはコードが所有する**、内部処理に LLM が関与する部品。例: signal 抽出器（質問 → 語彙閉集合）、文面生成、意味検索。単に「エージェント」と書いた場合はこちらを指す。
- **自律エージェント**: 制御フロー・ツール選択の主導権を **LLM 自身が持つ**もの。本システムでは MCP client（Claude / ChatGPT）のみ。判定パス（3 層判定・egress・記録）には置かない。

この語彙で言い直すと、本システムは「オーケストレーター（Harness / Rust・決定論）が、複数のエージェント（LLM コンポーネント）を固定の順序で呼び、各境界に検証ハーネス（scope 上書き・lineage 突合・egress・WORM）を置く」構成である。判断（結論）は常にオーケストレーター側の純関数が出す。

## ハーネスの定義（2 種類ある）

「ハーネス」という 1 語が 2 つの別物を指す。混ぜると設計が濁るので分ける。

### (A) 経路封鎖ハーネス（権限）

Rust で決定論的に実装する「経路の封鎖」。確実性が高いのは、判定をミスっても **そもそも query にスコープ外が乗らないから物理的に取得できない** という構造だからである。

```rust
let scope = resolve_scope(&actor, &project)?;     // deterministic
let filter = scope.to_query_filter();              // tenant/label/sensitivity を強制
let evidence = punkrecord.search(query, filter)?;  // filter は caller 改変不可
```

tool input で来た `tenant_id` / `labels` / `schema` は **信用せず捨て、Harness 側 scope で上書きする**。これで「権限外スキーマにアクセスさせない」は構造で保証される。

### (B) decision ハーネス（エスカレーション・回答可否）

こちらは経路封鎖では実現できない。「答えてよいか / 人に振るべきか」は単一 filter に畳み込めず、複数条件の評価結果だからである。

(B) の確実性の正体は「経路封鎖」ではなく **LLM を挟まない deterministic な decision function** であること。同じ入力なら必ず同じ判定が出る純関数であり、単体テスト可能であること。これが (B) の確実性である。

(A) と (B) は別物だが、1 本の pipeline で繋がる。pipeline 前半が (A)、後半が (B)。(B) は (A) の出力（scope と evidence）を入力に取る。

## 基本アーキテクチャ

```text
Claude / ChatGPT / other MCP client
  ↓ 認証情報付き MCP call
cs-support-mcp
  ├─ AuthN
  ├─ (A) AuthZ Harness / deterministic scope enforcement
  ├─ allowed evidence retrieval（scope filter 注入済み）
  ├─ (B) 3 層判定（後述）
  │     第1層 明示エスカレーションルール
  │     第2層 禁止領域
  │     第3層 回答可能性判定（GMR + 人間検証ループ）
  ├─ audit logging
  └─ know-how / learning record write
  ↓
vegapunk / PunkRecord
```

## 判定アーキテクチャ：3 層構造

質問は上から順に各層を通り、**先に止まった層で確定**する。後段は評価しない。安全に関わる層（1・2）を必ず先に置き、再利用が効く層（3）を最後に置く。この順序自体が安全保証である。第1層 advisory ルールに該当し、かつ known_resolution（KR）が選定されているターンだけは、KR と第1層 advisory の両方が確定に関与する（取次を確定し、KR の回答を同乗させる。下記「KR 同乗の取次」）。第1層 advisory と第2層が同時に当たる入力は第2層の取次である。

```text
質問
 ↓
[第1層] mandatory の明示エスカレーションルール（具体条件 → 具体ルーティング）
 ↓ 該当しない
[第2層] 禁止領域（健康・身体症状など、面で答えを禁止）
 ↓ 触れていない
[第1層] advisory の明示エスカレーションルール（選定済みの KR があれば回答を同乗）
 ↓ 該当しない
[第3層] 回答可能性判定（選定済みの known_resolution 再利用 → マニュアル直接性 → グレーは保留）
 ↓ 直接答えられる
回答
```

各層の判定材料の抽出（自然文を読む部分）は LLM が担い、判定・ルーティングの決定は必ず Rust ハーネスが持つ。これは全層共通の不変条件。

### 第1層 — 明示エスカレーションルール

- **役割**: 「この条件なら、この担当 / 部署へ」が事前確定しているピンポイントのルーティング。
- **判定の向き**: ブラックリスト（危険・要確認の具体条件を列挙）。
- **振り先**: ルールごとに固有（安全担当、品証、特定部署など）。
- **例**: health_food で異常申告 → 安全担当 / 化粧品で肌反応 + 継続可否 → 皮膚科リエゾン。
- **特徴**: マッチしたら問答無用で確定ルーティング、回答生成に進ませない（第1層 advisory に KR が選定されているターンを除く。下記「KR 同乗の取次」）。数は多くなくてよい。
- **学習**: 効かせない。固定ルール。メモ化対象外。
- **ルール属性 `customer_ack`（Issue #76）**: ルールは任意で顧客向けの受け止め文を宣言できる。`decide` に渡した signal 集合（会話単位の累積 signal 集合。取次済み `/api/reply` のターンでは今ターンの signal のみ。`docs/superpowers/specs/2026-10-14-answer-after-escalation-design.md` §2）にマッチする第 1 層ルールがちょうど 1 件で、そのルールが宣言を持つときだけ、`/{project_id}/api/reply` は LLM で受け止め文を生成せず宣言文をそのまま使う（NG 表現ゲート・取扱製品ゲートは通す。2 件以上マッチしたときは宣言を使わず LLM が作る。並び順・読み込み順には依存しない）。`binding` による抑止は無い（mandatory のルールも宣言できる。`hearing` 属性とは異なる扱い）。型・検証・伝搬経路の正本は `docs/superpowers/specs/2026-10-05-initial-cost-handoff-design.md`。
- **KR 同乗の取次**: 第1層 advisory ルールと選定済みの KR が同時に当たるターンは `Escalate`（`layer: 1`）で、`known_resolution_id` に KR の id を持つ。`/{project_id}/api/reply` では、部分回答が成立し（条件は `docs/superpowers/specs/2026-10-17-hearing-first-escalation-design.md`（以下 hearing-first）§7.3・§8 と `docs/superpowers/specs/2026-10-07-partial-answer-with-handoff-design.md`（以下 partial-answer）§3.1 に従う。`hearing` を宣言したルールに当たったターンは成立しない）、返信が聞き返しにならず、部分回答の下書きが返信に載ったときだけ、返信は KR の回答だけを材料にした下書きに取次の一文を足したものになる（合成は partial-answer §3.3。取次済み case の文面は `docs/superpowers/specs/2026-10-14-answer-after-escalation-design.md` §4）。それ以外のときは、`known_resolution_id` は付くが返信は通常の取次または聞き返しになり、KR の回答は載らない。MCP `evaluate_answerability` には聞き返しが無く、部分回答の下書きができたときは `customer_reply_draft` に KR の回答だけを材料にした同じ下書きが入る（`NO_ANSWER` や partial-answer §3.5 の歯止めで捨てられたときは入らない。`partial_answer`・`handoff_items` は partial-answer §3.4）。第1層 mandatory と第2層に当たるターンでは `decide` が選定済みの KR を持ち込まず、`known_resolution_id` は付かない。材料・部分回答の関連度条件・監査の扱いは hearing-first §8 に従う。選定は下記 S1-3「`evaluate` の KR 選定」。

### 第2層 — 禁止領域

- **役割**: 個別条件ではなく、領域そのものを面で禁止する安全線。
- **判定の向き**: 抽象度の高いブラックリスト（「健康判断」「身体症状」など領域を列挙）。面で塞ぐので列挙地獄に陥らない。
- **振り先**: 領域ごとの既定の受け皿。
- **例**: 「健康に該当する判断は答えない」「身体の異常申告はエスカレーション」。
- **特徴**: 触れたら必ず止める絶対線。クライアントごとに領域は変わるが、引いた線は学習で覆らない。
- **学習**: 効かせない（最重要）。known_resolution が何件積もろうと、禁止領域は毎回フル評価。GMR の「確定したら再計算しない」を **適用しない** 領域。

第1層・第2層が「使うほど賢くなるが、安全は一切緩まない」の土台。「判断するか否か（禁止線）」はメモ化しない。「どう答えるか（禁止線を抜けた後）」だけメモ化する。

### 第3層 — 回答可能性判定（ノウハウ蓄積 / GMR が効く層）

- **役割**: 禁止線を通過した質問について「確証を持って答えられるか」を判定。実用性のダイヤルであり、学習で射程が広がる層。
- **判定の向き**: ホワイトリストの事前列挙ではなく、**「取得根拠（マニュアル記載 / known_resolution）がこの質問に直接答えているか」** で測る。

> ホワイトリスト（答えてよい質問を事前列挙）を既定にすると「ほぼ全部エスカレーション」になり、CS エージェントとして使い物にならない。だから第3層は列挙ではなく「根拠と質問の直接性」で判定する。事前列挙の限界を受けない。

内部は GMR の枠組みで 2 段:

```text
(a) Δ判定: この質問は known_resolution（検証済みノウハウ）の適用条件内に収まるか？
      収まる（Δ=なし）→ 確定経路を再利用＝自動回答（再計算しない）
      収まらない（Δ=あり）→ (b)へ
(b) 差分評価: マニュアル記載が、その差分に直接答えているか？
      答えている → 回答（この経路を新たな確定候補として記録）
      答えていない（グレー）→ エスカレーション（＝学習の入口）
```

### 層ごとの性質の対比

| | 第1層 | 第2層 | 第3層 |
|---|---|---|---|
| 列挙の粒度 | 具体条件 | 抽象領域（面） | 列挙しない（根拠との突合） |
| 判定の向き | ブラックリスト | ブラックリスト | 根拠の直接性 |
| 振り先 | 固有・具体 | 領域の既定受け皿 | 回答 or 保留→人 |
| 学習 | 効かない | 効かない（絶対線） | 効く（GMR + 人間検証） |
| メモ化 | しない | しない | する |

### 追記: Jev（TypeSafe System One）の適用範囲（Issue #56 / #58、2026-09-21）

外部の型付き判断器 Jev（TypeSafe System One、`server/src/jev.rs`）を、**第1層のうちヒアリング契約 `product_and_symptom` を宣言したルール（実データでは `warranty-failure` のみ）にマッチしたターンに限り**、聞き返し（Clarify）か即エスカレーション（EscalationReply）かの分岐に使う（Issue #58）。Jev の `has_enough_info`（0〜1。質問定義は `server/data/urtect/jev-questions.json`）が「顧客が話した情報の十分性（対象の製品と具体的な症状の両方が分かるか）」を測る。マニュアル材料のカバレッジ不足で決まる `missing` は顧客情報の十分性を表さないため、この経路に限り置き換えた。

- **適用対象**: `/{project_id}/api/reply` の、**マッチした第1層ルールが `product_and_symptom` のヒアリング契約を宣言しているターンのみ**（`layer == 1` かつ `AnswerDecision::Escalate.hearing == Some(HearingContract::ProductAndSymptom)`、抽出が lexicon fallback に落ちておらず、case が確定済みでないこと）。`rules.json` の `escalation_rules[].hearing` でルール自身が宣言し、`warranty-failure` にだけ付ける。
- **なぜ binding（advisory か）で判別しないか**: `rules.json` の advisory は 2 件あり情報の契約が違う。`warranty-failure`（製品の故障）は型番と症状が要るが、`contract-billing`（契約・請求）は型番も症状も関係ない。`has_enough_info` の基準と聞き返し文言は型番と症状を対象にしているため、advisory 全件を対象にすると、十分に具体的な契約・請求の問い合わせが無関係なヒアリングへ流れ、Issue #58 が直そうとした「質問ばかりで話が進まない」不具合が別の入口で再現する（PR #60 の Copilot 指摘）。rule_id では分岐せず、宣言で判別する。**宣言の無い advisory ルール（`contract-billing`）は Jev を呼ばず、従来の `missing` ベース判定のまま**。mandatory ルールは宣言があっても無効（実行時に `EscalationRule::hearing_contract()` が `None` にする。`ingest_rules` も投入前に拒否する）。
- **第三者（TypeSafe）への送信範囲**: 送信されるのは今ターンの顧客発話に加えて、過去の顧客発話（最大 6 件・合計 2,000 字まで、時系列昇順）。発話は途中で切り詰めず、超過分は古い側から丸ごと落とす。assistant 発話は送信しない。送信が発生するのは対象ターン（上記の、`warranty-failure` にマッチしたターン）に限る。**`contract-billing` にマッチしたターンでは顧客発話を送信しない。** 本番 `config.cloudrun.toml` は `[jev] enabled = true` であり、この変更をデプロイした revision からは対象ターンで送信が発生する（他の config は既定の `[jev] enabled = false` のまま）。
- **従来どおり Jev を使わない**: 宣言の無い第1層ルール（`contract-billing` を含む）・第1層 mandatory・第2層・第3層・MCP `evaluate_answerability` 経路。mandatory の即時エスカレーション契約は不変。
- **宣言の永続化**: vegapunk の `EscalationRule` ノードの `hearing` 属性（`schema/cs-schema.yml` / `schema/cs-support.yml` に宣言）。`ingest_rules` が書き、`harness::knowledge::escalation_rule_from_attributes` が読む。**`hearing` は MCP の出力契約には載せない**（`AnswerDecision::Escalate.hearing` は `#[serde(skip)]`）。
- **投入前の検証（mandatory の保証を綴りミスで失わせない）**: `ingest_rules` は rules ファイルの未知フィールド名（`deny_unknown_fields`）・**`binding` の省略（`binding` は必須で既定値は無い）と未知の `binding` 値**（`"manadatory"` / `"Mandatory"` 等。完全一致のみ受理。`escalation_rules` と `prohibited_domains` の両方）・未知の `hearing` 値・mandatory への `hearing` 宣言を、vegapunk へ接続する前にエラーで拒否する。実行時のローダは未知の `binding`・属性なしを advisory に倒す（fail-back）ため、投入側で落とさないと mandatory の綴りミスや書き忘れが黙って advisory になり、mandatory の即時エスカレーション保証（`match_layer1` の mandatory 優先・`decide` の `missing` 抑止・`hearing` の mandatory ガード）が同時に破れる。ローダは未知の値へ倒すときに warn（種別・ID・値）を残す（属性なしは旧ノード互換として advisory に倒すが warn は出さない。ルールのロードは evaluate ごとに走るため）。CLI が fail-closed、ローダが fail-back という非対称は意図した設計（ローダを fail-closed にすると 1 件のエラーで第1層・第2層の全ルールが読めなくなる）。
- **fail-back（fail-closed にしない）**: Jev の無効設定（`[jev] enabled = false`）・HTTP エラー・タイムアウト・応答欠落はすべて、従来の `missing` ベース判定（`decide_reply_action`）へ倒す。Jev の障害で応答を止めない。
- **不変条件との関係**: 「各層の判定材料の抽出は LLM が担い、判定・ルーティングの決定は必ず Rust ハーネスが持つ」（上記）は保たれている。Jev が返すのは判定材料（顧客情報の十分性スコア）だけであり、閾値（`[jev] enough_info_threshold`、既定 0.5）との比較と分岐の決定は Rust 側（`server/src/api.rs::decide_jev_hearing_action`）が持つ。
- **導入状況**: `config.cloudrun.toml` を 2026-09-25 に `[jev] enabled = true` へ変更し、main マージ後の CI デプロイで本番に反映される。有効化前の確認項目とその消化状況は design doc §7 を参照（一部未消化のまま残っている）。Issue #56 設計の「全質問の結果を記録する shadow ログ」自体は依然として未実装。

詳細は `docs/superpowers/specs/2026-09-21-jev-shadow-design.md` §7（Jev へ渡す state・閾値・フォールバック・監査を含む）。他の層・質問への拡張（実会話記録による較正確認後の判定置き換え検討）は同 design doc §6 を参照。

### 追記: 全ルールのヒアリング先行化（Issue #109、2026-10-17、設計承認済み・実装中）

**設計の正本は `docs/superpowers/specs/2026-10-17-hearing-first-escalation-design.md`。** 実装は 4 本の PR（同 §12。子 Issue #103 / #110 / #111 / #112）に分かれ、**各 PR がそれぞれ挙動を変える**。本書の記述は、下表の PR が main に入った時点でその PR が置き換える（各 PR が同じ PR 内で本書を更新する）。該当 PR が入るまでは現行記述が実装と一致している。PR 1（#103）の置き換えは本書に反映済みのため、下表は PR 2〜4 のみを載せる。

| PR（子 Issue） | 変わる挙動 | 置き換わる本書の記述 |
| --- | --- | --- |
| PR 2（#110） | 第2層（禁止領域）を第1層 mandatory より先に評価する。`electrical-work` はパターン（「電気工事」「高所作業」）のみで発火する。MCP でも、これらのパターンを含む工事の質問の監査ラベルが `construction-risk` から `electrical-work` に変わる（設計 §2.3）。`electrical-work` の取次は取り次ぐ項目を持たなくなるため、部分回答が付かない（設計 §2.3） | 上記「判定アーキテクチャ：3 層構造」の層の順序の図と「安全に関わる層（1・2）を必ず先に置き」、下記「例: `search_manual`」の「9. 第1層 mandatory → 第2層 → 第1層 advisory → 第3層 の順に判定する」（PR 2 はこの項目と上記 3 層の図で第2層を第1層 mandatory より先に移す）、下記「S1-1. パイプライン（Step 1 の確定フロー）」の第1層・第2層の順序 |
| PR 3（#111） | `/{project_id}/api/reply` で第1層ルールにマッチすると、advisory・mandatory を問わず「ヒアリング → 材料で回答 → 解決確認」の取り扱い（handling）に入る。ヒアリング後すぐ取り次ぐのは `after_hearing = handoff` のルール（`initial-cost-quote`）だけで、ほかは答えられない・解決しない場合、または回答の回数上限に達した場合に取り次ぐ（聞き返しの回数上限に達したときは、聞き取れた範囲で回答に進み、材料で答えられなければ取り次ぐ）。`human-handoff` もまず用件を聞く（同じ発話で具体的なルールの signal が出ていれば、そのルールの取り扱いに入る）。取り扱いからの取次の受け止め文は取り扱い中ルールの `customer_ack`。Jev（TypeSafe）へは全ルールのヒアリングと解決確認で顧客発話を送る（assistant 発話は送らない。`[jev] enabled = false` で全停止）。`ingest_rules` は mandatory への `hearing` 宣言を受理し、`hearing` / `hearing_items_ja` / `after_hearing` を必須にする（設計 §3〜§7.3、§9） | 上記「第1層 — 明示エスカレーションルール」の「マッチしたら問答無用で確定ルーティング、回答生成に進ませない」と `customer_ack` の「ちょうど 1 件」の条件（取り扱いからの取次について）、上記「追記: Jev（TypeSafe System One）の適用範囲（Issue #56 / #58、2026-09-21）」の適用対象・第三者への送信範囲・「mandatory の即時エスカレーション契約は不変」・投入前の検証、下記「課題 3: 確実なエスカレーション」の「該当したら問答無用でそこへ振る（第1層）」と回答生成への経路を閉じる記述と「第1層・第2層で回答生成への経路が閉じるという本 spec の判定思想」（第1層について）、下記「追記: 会話フロー v1.1（聞き返し・営業時間・希望時間帯、Issue #17）」の冒頭の「`/api/reply` 経路に限り、応答決定を「即答 / 聞き返し（最大3ターン）/ 文脈化エスカレーション」の3値へ拡張し、…」（第1層マッチ時は取り扱いの「ヒアリング → 回答 → 解決確認」になることについて）と Issue #54 改訂、下記「S1-1. パイプライン（Step 1 の確定フロー）」の「第1層 escalation_rule 照合 → マッチ: 固有ルーティングで確定」、インターフェース層「LINE アダプタは判断ゼロ」項の「会話履歴は原則…判定には使わない」と `warranty-failure` 限定の Jev 例外、ロードマップ「フルリプレイス回避 — Step 1 実装への遵守事項（追加）」1 の「会話履歴の言質は判定入力にしない」の例外注記、インターフェース層の「判定・応答文生成・egress_gate はすべて `Harness::evaluate()`（本ドキュメントが定義する decision ハーネス）に閉じる。」「`/api/reply` はその薄い HTTP アダプタであり、…判定ロジックを持たない。」「3 層判定・signal 抽出・escalation 判定・grade 運用は、…**同一**で、この節による変更はない。」「`/api/reply` は `evaluate()` を経路として追加しただけで、判定層・会話層に変更を加えていない。」、「Escalate では内部マニュアル本文を LLM に渡さない。」の項（「答える材料をそもそも渡さない」構造の担保）とその 2026-10-07 改訂注記の「条件を満たさない `Escalate` では本節の記述どおり材料を渡さない。」（PR 3 の取り扱いの回答ステップ `draft_handling_answer` が材料を渡すことについて。`build_reply_brief` 自体と MCP 経路は変わらない）、「経路ごとの生成方針（Issue #78）」の「`/api/reply` とアドバイザ経由（homesec）は判定が取次のとき、…には生成しない（取次では受け止め文と決定的ブロック・または聞き返しで応答を組み立て、…）」（第1層の取り扱いでは返信を回答ステップが作ることについて。`evaluate` 自身の下書きを生成しない点は変わらない）（いずれも `/api/reply` の会話層について） |
| PR 4（#112） | 取次時に取次サマリ（見出し「用件」「聞き取った内容」「案内した対処」「結果」）を生成し、管理画面のスレッド詳細に表示する。PR 3 から PR 4 までの間はサマリが無い（設計 §7.1） | なし（追加のみ） |

MCP `evaluate_answerability` は取り扱いを持たない。MCP に及ぶ今後の変更は、PR 2 の第2層の評価順・`electrical-work`・監査ラベル、ルール順序の決定論化（`order` 属性）、PR 3 の `Escalate.hearing` の扱い（legacy ではないルールでは付かなくなるため、`warranty-failure` の取次でも部分回答の `HearingDeclared` 除外が外れ、部分回答の対象になる）。MCP の `clarification_allowed` の算出式（`server/src/harness/mod.rs` の `clarification_allowed`）は変わらない。判定に従って値が決まる入力は 2 つある。1 つは判定順で、第1層 advisory と第2層が同時に当たる入力は第2層の取次になり、`clarification_allowed` は第2層を常に `false` にする（`_` の腕）。もう 1 つは KR 選定（設計 §8）で、第1層に当たらない入力では、選定された KR の有無により第3層グレー（`UnknownAddedSignal` / `InsufficientDirectness`）の `true` と `Allowed` の `false` が入れ替わる（マニュアル根拠が `evidence_sufficient` を満たさない入力に限る。根拠が十分な入力は KR の有無にかかわらず `Allowed` の `false` である）。KR が選ばれれば `false`、選ばれなければ（適用可否判定が失敗した場合を含む）`true` である。第1層 advisory に当たる入力では、`missing` がマニュアル根拠だけで決まるため、KR の有無は値を変えない。PR 2 の判定順の変更では値は変わらない（第1層 mandatory は `missing` が常に空で、第2層と同じ `false`）。

ユーザー承認済みの本番挙動の変更（2026-10-18）: 安全注意文 2 件と解決時の返信文は固定文、`initial-cost-quote` は部分回答を付けずにヒアリング後に取り次ぐ、`warranty-failure` は取次済み案件と MCP で部分回答の対象になる、`data/rules.sample.json` のエスカレーションルール 2 件を削除する。

## 課題 1: ノウハウの蓄積（GMR + 人間検証ループ）

ノウハウの蓄積とは、元データから情報を取得するだけではなく、「その情報をどう活用して回答すべきか」「実際にどう回答したか」「結果がどうだったか」を PunkRecord に残し、次回以降の回答品質に活かす仕組みである。

### GMR をどう位置づけるか

GMR（Graph-Memorized Reasoning, スライド由来の構想用語であり一般的な学術用語ではない）の核は「すでに確定した判断経路を再計算しない」。決定済み部分グラフを永続化し、新規タスクでは既存トポロジーとの差分（Δ）だけを再計算する。

ただし GMR の素直な実装が生むのは **効率（同じ・近い問いが安く速くなる）** であって、**能力向上（前は解けなかったものが解ける）ではない**。

- 能力向上（射程の拡大）の種を入れるのは **人間の検証ループ**。担当者が新しい正解を与えた瞬間に射程が広がる。
- GMR / 差分推論は、その種を **類似質問へ展開** して効果範囲を広げる係。

つまり「使うほど賢くなる」は、能力の源泉が人間であっても体感として成立する。GMR は「能力を上げる仕組み」ではなく「人間検証で得た知識を安く配り、類似質問へ展開する仕組み」と位置づける。投資先を間違えない（最初に作り込むのは GMR の精緻化ではなく検証ループの質）。

### CS に GMR を持ち込む際の絶対条件

GMR が前提にする「同じ入力なら同じ答えでよい」は CS では成立しない。同じ質問文でも、商品ロット・契約・時期・個体状態が違えば答えが変わる。陳腐化した経路の無条件再利用は事故になる。

したがって再利用には **適用条件（known_resolution が想定する前提の集合）** を必ず持たせ、新質問がその条件内に収まるときだけ再利用する。

### 射程はどう広がるか（一般ルールと例外ルールの追加）

例: 「変色」に対し「自然変色なので食べて OK」が検証済みルールとして存在する。

- 大前提（崩してはいけない）: 「変色 + カビ」は「変色」より条件が多く、「変色」の既存ルールの射程が及ぶか自明でない。厳密な集合照合の経路（`search_known_resolutions`・`match_advisor_known_resolution`・第3層の理由判定）では、未知の追加条件が 1 つでもあれば既存ルールを適用しない。`evaluate` では、蓄積 signal に危険 signal があれば KR を選定せず、無ければ LLM の適用可否判定が、KR の適用範囲が追加条件を含むかを決める（S1-3「`evaluate` の KR 選定」、設計 §8）。
- 進化: 「変色 + カビ」に専用の known_resolution が無い場合、担当者が「変色 + カビ → 廃棄」という **新しいルールを追加** すると、次回からは厳密な集合照合の経路では専用ルールがより具体的な KR として適用される。`evaluate` では、危険 signal が無ければ専用ルールが具体度の高い候補として先頭に並び、LLM の適用可否判定が選定を決める（S1-3「`evaluate` の KR 選定」）。これが GMR の進化＝決定済み部分グラフに枝が 1 本増えること。

知識ベースの操作は「上書き」「否定」ではなく **「より具体的な条件を持つルールの追加（insert）」**。既存の一般ルールは無傷のまま、隣に例外ルールが生える。照合時は **条件がより具体的に一致するルール（例外ルール）が優先** される。

> GMR の進化の定義: 「専用ルールが無くてエスカレーションされた条件」に対し担当者が新ルールを追加し、グラフに枝が 1 本増えること。進化の単位は「ルール 1 本の追加」、トリガーは「大前提によるエスカレーション」、担い手は「担当者の新ルール付与」。量が自動で広げるのではなく、未経験条件との遭遇 + 人間評価を 1 件ずつ経て離散的に広がる。

### ルール照合の核心（signal 正規化と包含判定）

照合は「質問文 vs ルール文」の直接比較ではない。間に **「条件への正規化」** 工程が必須。

区別すべき 2 軸:

- **軸1: 表現のゆれ（同じ意味か）** — 「変色」「色が変わった」「色味がおかしい」は同じ条件。意味で吸収して一致させる。文字列完全一致は不可。**→ LLM（意味的正規化）**。
- **軸2: 条件の増減（射程の問題）** — 「変色」と「変色 + カビ」は違う条件。カビという追加条件を厳密に区別する。**→ Rust（signal 集合の集合演算）**。この厳密な照合は `search_known_resolutions`・ホームセキュリティアドバイザ自身の KR 照合（`match_advisor_known_resolution`、`advisor/materials.rs`）・`evaluate` の第3層の理由判定で使う。アドバイザの CS サポートモードは `evaluate` を通るため、`evaluate` の KR 選定に従う。`evaluate` の KR 選定は残余 signal を許す候補抽出（Rust）と LLM の適用可否判定で行う（S1-3「`evaluate` の KR 選定」）。

正規化＝自然文を標準化された条件語（signal）の集合に落とすこと。これが「signal 抽出」の正体。

厳密な集合照合の経路（`search_known_resolutions`・`match_advisor_known_resolution`・第3層の理由判定）の照合の既定（`evaluate` の KR 選定は S1-3「`evaluate` の KR 選定」に従う）:

```text
質問を signal 集合に正規化する（表現ゆれは意味で吸収、疑わしい語は必ず signal として立てる）
 → ルールの想定 signal 集合と照合する
 → 質問側に、ルールが想定していない signal が 1 つでも残ればマッチ不可＝エスカレーション
 → 候補が複数あれば、条件具体度（signal 数）が最大のルール（最も具体的な一致）を選ぶ
```

急所: 正規化（LLM）が signal を取りこぼすと、危険な追加条件を見落として誤マッチする。軸2 の照合（厳密な Rust 照合も、`evaluate` の候補抽出と適用可否判定も）は、入力 signal 集合が不完全なら防げない。よって **正規化は「signal を取りこぼさない」ことを最優先** とし、疑わしい語は必ず signal として立てる（立てれば追加条件として残る。厳密な照合の経路では KR が適用不可になり、`evaluate` では危険 signal なら KR を選定せず、それ以外は適用可否判定が残余 signal を評価する）。

### 「正しい判断の保証」は機械単体では不可能、という割り切り

機械単体で「正しさを保証する」ことはできない。できるのは「正しい判断に近づける」「間違ったときに止める」まで。AI の自律判断で安全領域の正しさを保証する、は捨てる。人間を経路に残すことで実用にする。

具体的には、完全な包含判定（質問の全条件を漏れなく構造化）は LLM 依存で取りこぼしが安全側に倒れないため厳密には実現困難。代わりに次の近似で現実的精度に乗せる。

1. 「全条件の網羅抽出」ではなく「再利用を禁止すべき signal が含まれていないか」の **逸脱検出** に振り替える（第2層の禁止領域チェックと同じ仕組みを流用）。
2. 再利用対象を **同一商品 × 同一質問型** で先に粗く絞り、判定空間を小さくする。
3. 適用条件は **人間（承認者）が明示的に書く**。LLM に推測させない。機械は逸脱検出だけ担う。
4. 技術で保証しきれない残留リスクは、**第2層の領域設定で被害の上限を抑える**（危険領域はそもそも第3層の再利用対象に入れない）。多層防御。

### 直近の現実的初手: AI 草案 + 人間承認（＝知識蓄積の手段）

承認は **known_resolution を蓄積・昇格させるための検証手段**であり、誤答を許容する根拠ではない。誤答はフェーズ・利用者を問わず NG で、誤答になるかもしれないものはエスカレーションに倒す——この基準は全フェーズ不変。

そのうえで、グレーとしてエスカレーションされた質問には AI が草案を作って添付する（文面は AI が作り、学習履歴として残る）。担当者の負荷は「ゼロから書く」→「草案をレビューして承認」に変わり、承認・却下・修正が全て学習データになる。担当者利用フェーズ（Step 1）は authoritative な訂正を同一画面で最も得やすい環境であり、蓄積が最速で回る。

### 昇格・降格（動的な格付け）

承認済み事例が溜まると、経験済みパターンの **確信度** が上がる（ただし射程＝幅は人間評価でしか広がらない。量だけでは広がらない）。これを動的な格付けで扱う。

```text
初期: 全件 (3)。AI 草案、人が承認。安全最優先で蓄積開始。
中期: 承認回数・却下率・承認者多様性が閾値を超えた known_resolution を
      「自動回答 + 事後監査」に格上げ。担当者は格上げ済みパターンから解放。
常時: 未経験パターンは、何があっても (3) に戻る（承認必須）。自動化しない。条件が増えた質問は、厳密な集合照合の経路では適用不可、`evaluate` では危険 signal があれば KR を選定せず、無ければ LLM の適用可否判定に従う（S1-3「`evaluate` の KR 選定」）。
監査: 自動回答へ格上げ済みでも、却下が一定数出たら承認必須へ降格。一方通行にしない。
```

深さ方向（経験済みパターンの自動化）は量で進む。幅方向（未経験パターンへの対応）は人間評価でしか進まない。この非対称を設計に組み込む。

### 保存対象

- 顧客質問 / 正規化された signal 集合
- 対応 actor
- tenant / project / customer context
- 対象 product / document / section
- 参照した manual evidence
- 参照した過去事例 / known_resolution
- 回答可能性判定（どの層で確定したか）
- エスカレーション判定
- 最終回答文（AI 草案 / 承認後）
- 担当者による承認 / 却下 / 修正差分
- 解決 / 未解決 / 再問い合わせ / 誤回答などの outcome
- 後続 feedback

### 想定 PunkRecord record type

- `support_case`
- `answer_attempt`
- `answer_evidence`
- `operator_feedback`
- `escalation_event`
- `escalation_rule`（第1層）
- `prohibited_domain`（第2層）
- `known_resolution`（第3層のルール。OK 回答も NG 回答も同枠）
- `audit_event`

### known_resolution が保持すべきフィールド

- **条件集合（signal 集合）**: どの signal が揃ったとき適用されるか。
- **条件具体度**: signal 集合の大きさ。照合の優先度を決める（多い方が優先）。
- **回答**: その条件下での正しい答え。OK 回答も NG 回答（廃棄案内など）も同じ枠。
- **適用条件（前提）**: 商品 / ロット / 契約 / 時期など、再利用してよい範囲。人間が記述する。
- **由来**: 誰がいつ追加したか、どの escalation 起点か。
- **承認カウント / 却下カウント / 承認者集合**: 昇格・降格の判定材料。
- **現在の格付け**: 承認必須 / 自動回答（事後監査）/ 降格中。

### 制約

- 過去回答は、適用条件・権限条件・根拠・outcome と一緒に扱う。
- 生の `answer_attempt` を学習済み正解として扱わない。人が承認した `known_resolution` のみ自動回答の根拠になる。
- 参照できる過去事例も actor の access scope で制限する。known_resolution 自体にも scope / sensitivity を持たせ、(A) の filter を通す（actor A が見られない事例由来の知識が actor A への回答に漏れない）。
- known_resolution は第1層 mandatory・第2層を **バイパスできない**。判定順序がそのまま安全保証。第1層 advisory には取次を確定したうえで KR の回答を同乗させる（上記「KR 同乗の取次」）。
- ノウハウ record と audit record は相互参照可能にする。
- 回答改善に使った record を後から監査できるようにする。

## 課題 2: 権限管理

コールセンターでは、同じ担当者が複数企業の問い合わせを扱う。単一企業内でもロール・研修状態・契約・担当範囲でアクセス可能情報が異なる。

権限ごとに MCP / endpoint を分ける案は、actor × tenant × role の組合せ爆発・scope 変更ごとの再デプロイ・監査の分散を招くため採らない。**ハーネス（A）が AccessScope を一箇所で算出し query に注入する。** 柔軟性・監査一元化の両面で優れる。

### AccessScope 算出の中身（ポリシー評価器の選択）

`AccessPolicy` の評価方式に選択肢がある。

- ハードコードの Rust ロジックで始める。
- policy が増えたら宣言的ポリシーエンジン **Cedar**（Rust 製、ライブラリとして組み込める）に寄せる。Cedar は Harness 内部の評価器であり、判断主体は依然 Harness。「認可を MCP 外部の任意レイヤだけに任せる」には抵触しない。Rust 単一バイナリ方針とも整合する。
- OPA は Rego + 別プロセス常駐になり Rust 単一バイナリ方針と相性が悪いので採らない。

段階導入（ハードコード → Cedar）が現実的。最初から宣言的にしたいなら最初から Cedar でもよい。

**境界（重要）**: Cedar は `actor → scope` の認可（誰がどの tenant / label にアクセスできるか）に使う。`evidence_sufficient`（動的に取得した evidence 集合への数量・kind・しきい値の評価）は Cedar に入れない。ここは独自の typed policy + Rust 評価器が担う。権限とエスカレーションは pipeline で繋がるが、ポリシーの表現形式は別物にする。

### Harness の責務

- MCP request の認証情報から actor を確定する。
- actor の tenant / organization / role / entitlement / training status を解決する。
- project_id から利用可能な tenant / schema 候補を解決する。
- actor と project から access scope を deterministic に算出する。
- tool input の scope 関連値を信用せず、Harness 側の scope で上書きする。
- vegapunk / PunkRecord query に必ず scope filter を注入する。
- 未許可 evidence を MCP response に含めない。
- 誰が、いつ、どの scope で、何を検索し、何を回答根拠に使ったかを audit record に残す。

### 初期 model 候補

- `Actor` / `Tenant` / `Project` / `Role` / `Entitlement`
- `AccessPolicy` / `AccessScope` / `EvidenceScope`
- `Sensitivity` / `DataLabel`

`AccessScope` は少なくとも次を表現する。

- 参照可能 tenant / project / schema
- 参照可能 product / document / section / case / playbook の範囲
- 最大 sensitivity / 許可 data label
- write 可能 record type

## 課題 3: 確実なエスカレーション

> 初版はエスカレーションを「権限外・情報量不足・法務 / 個人情報」に寄せていたが、これは本質を外していた。本質は **結果の重大性** にある。

マニュアルに記載があり、アクセス権もあり、根拠レコードも揃っていても、答えてはいけない質問がある。

- 健康食品の色が変わったが食べてよいか
- 美容品で肌がピリピリするが継続してよいか
- 商品仕様だが、安全性の観点で専門家判断が要るか

これらは権限でも情報量でもなく、**誤ると健康被害になる＝個別状況への安全性判断を人間（専門家・担当）がすべき領域** だから止める。マニュアルに「常温保存可」とあっても「変色した個体を食べてよいか」は記載の射程外であり、ここを LLM が記載から類推して答えることが事故。

エスカレーションは「答えられるか否かの副産物」ではなく、**それ自体が独立した、絶対に守られるルーティング**。「この条件 → 担当 A」「この条件 → 部署 B」が先に定義され、該当したら問答無用でそこへ振る（第1層）。さらに領域単位で面を塞ぐ（第2層）。LLM がどう思おうと迂回できない。

判定の確実性は、(B) のとおり「LLM を挟まない deterministic な decision function」として担保する。エスカレーションも、第1層・第2層にマッチしたら回答生成への経路が閉じ、ルーティング先だけが返る。

### message_policy の扱い（初版からの修正）

初版は `message_policy` を Harness が固定文言で持つ設計だったが、これは過剰。Harness は **「開示してよい情報の範囲」** を返し、文面そのものは生成側（client）が作る。Harness は制約（例: 権限不足の詳細を顧客に開示しない）を返し、文面生成は分離する。

#### 追記: デモ用の返信文下書き（`customer_reply_draft`）

**上記の結論は変えない。** `disclosure_scope` が開示範囲の権威であり、文面の正本は client 側である。

そのうえで、`evaluate_answerability` は **デモ用のシミュレーション出力**として顧客向け返信文の下書きを 1 案返せる。目的は「利用者が問い合わせ本文を貼るだけで、実際どういう回答になるかを見せる」ことにある。判定結果（`escalate` 等）だけでは、チャットボットとしての最終成果物が伝わらないため。

- **権威ではない。** フィールド名・tool description・実装モジュール名すべてに `draft` を含め、「検証前の下書き」であることを型で示す。送信前の担当者確認を前提とする
- **kill switch**: `[harness] customer_reply_draft_enabled`（既定 **false**）。本番デモ構成でのみ true にする。`[llm] enabled = false` なら下書きは生成されない（起動時 warn のうえ常に `null`）
- **経路ごとの生成方針（Issue #78）**: 上記 kill switch が有効でも、`Harness::evaluate` の呼び出し経路ごとに下書きを生成するかどうかが異なる。`evaluate_answerability`（MCP）は取次時も含め常に生成するが、`/api/reply` とアドバイザ経由（homesec）は判定が取次のとき、LLM 分類失敗（`LexiconFallback`）のターン、二段目ゲート（確定した取扱外製品への言及）が打ち切るターンには生成しない（取次では受け止め文と決定的ブロック・または聞き返しで応答を組み立て、`LexiconFallback` では判定によらず取次応答へ倒し、二段目ゲートは判定によらず取扱外の定型応答を返すため、いずれも下書きを使わず捨てる）。契約の正本は `docs/superpowers/specs/2026-10-05-skip-unused-draft-and-ack-log-design.md` §2
- **出口ゲート（S1-4）を必ず通す。** 生成した下書きは `egress_gate` を通し、`block` / `abstain` なら `null` にして理由を warn に残す。本 spec の「egress 位置の固定」（AI 生成 draft も人間製 outbound も同一ゲートを通す・人間製も信頼しない）は、**サーバ生成の下書きにこそ最初に適用される**。この経路を迂回させないこと
- **顧客向けの文に内部の呼び名と出典の言及を書かない（Issue #106）。** 規則は 2 つ。(1) 自社データ（Punk Records の材料・known_resolution）から答えるときは、出典・資料・マニュアルの呼び名と「〜によると」を一切書かない。内容を当社の案内として直接書く。(2) 一般論から答えるときも出典は書かない。顧客が自分で行く必要がある先だけを「案内先」として示す（他社サポートページ等）。現行の CS 返信は一般論の検索をしないため、(2) は文面生成の方針として置く。担保は二重で、共有定数 `SOURCE_MENTION_BAN_RULE`（`server/src/harness/prompt_input.rs`）を返信文下書き（`harness::reply::build_reply_system_prompt` の「内部情報の秘匿規則」）・聞き返し文（`harness::clarify`）・受け止め文（`harness::escalation_reply`）の 3 つの prompt に入れてこの規則を指示し、NG 辞書の `customer_leak_terms`（`server/data/urtect/ng-dictionary.json`、S1-4）に一致した文を `egress_gate` が `block` にする。この `block` は `egress_gate` を通る全ての文に適用される（辞書を分けない）: 返信文下書きは `customer_reply_draft` が `null` になり warn に語が出る。聞き返し文・受け止め文は固定文へ差し替わる（`prompt_input::apply_egress_gate_or_fallback`）。MCP `record_answer_attempt` の担当者の送信文は拒否される。known_resolution の登録（`Harness::admit_known_resolution`、MCP `add_known_resolution` と管理画面）は回答本文に語が含まれると `answer contains blocked term` で拒否される（egress を通らない文を知識として登録させない、という既存の方針に合わせる）。`<資料N 出典: …>` タグは LLM への入力構造（偽装防止）であって顧客向けの文ではないので残す
- **Escalate では内部マニュアル本文を LLM に渡さない。** `harness::reply::build_reply_brief` が Escalate のとき抜粋を必ず空にする。プロンプトで「答えるな」と指示するのではなく、**答える材料をそもそも渡さない**構造で担保する（第1層・第2層で回答生成への経路が閉じるという本 spec の判定思想を、文面生成でも再現する）
  - **保証の射程を取り違えないこと。** 構造的に保証されるのは「**内部マニュアル本文が漏れない**」ことであって、「下書きに解決方法が書かれない」ことではない。モデルの事前知識や、顧客が問い合わせ本文に書いた手順は混じりうる。後者はプロンプト指示と区切り無害化（`neutralize_delimiters`）で減らしているだけである
  - **2026-10-07 改訂**: 上記の「Escalate のとき抜粋を必ず空にする」は、`docs/superpowers/specs/2026-10-07-partial-answer-with-handoff-design.md` §3.1 の部分回答条件（取り次ぐ項目が1つ以上・関連十分・未取次・下書き有効）を満たすときに限り置き換わり、`Allowed` と同じ材料（上位3件・各2,500字まで）を渡す。漏洩防止はプロンプト指示・既存の egress gate・同書 §3.5 の歯止め（取り次ぐ項目の表層形を含む文での金額断定検出・`NO_ANSWER`。2026-10-09 改訂でラベル網羅検査は廃止し、取次の一文はコードが `handoff_items` から決定論で組み立てる）で代替する。条件を満たさない `Escalate` では本節の記述どおり材料を渡さない。
  - **2026-10-13 改訂（同書 §10・§11）**: 第 1・2 層の取次で取り次ぐ項目があるターンは、質問文の検索に加えて、マッチした signal の lexicon `description` + `surface_forms` を検索語にした補助検索を行い、質問文の上位 2 件 + 補助検索の上位 1 件（必ず 1 枠）を材料にする（顧客の言い回しに材料の語が無くても、判定が指す話題の材料を渡す）。補助検索の結果は `best_manual_score`・`hits`・監査の取得物にも含める。失敗は warn して質問文の結果だけで続行する。料金節の材料は `ingest_urtect_lp` が「ラベル: 値」の行構造に整形する（値の無いラベルは「金額の記載なし」。コードに料金文言を持たない。構造が取れない HTML は fail closed）。
  - 顧客は問い合わせ本文に区切りタグを書けるため、埋め込み前に山括弧を全角へ寄せて**顧客由来の `<資料>` 偽装**を塞ぐ。これが無いと、escalate でも顧客が書いた「解決方法」を下書きに載せさせられる
- **Allowed では判定が `evidence_section_keys` に採った材料のみを渡す。** KR 由来は `evidence_section_keys` が空になるため `kr.answer`（承認済みの正本回答）を渡す。引けない場合は材料ゼロのままとし、**でっち上げた材料は渡さない**
  - **現行のいずれの `manual_schema` 経路でも `evidence_section_keys` は hits 全件と一致する。** `harness::evaluate` は `match ctx.manual_schema` の**外**で `section_hits` 全件から `section_keys` を作り、それを `decision::decide` の `best_manual_sections` として渡すため。**ManualV1 固有ではない**（`ManualSchemaKind` の `#[default]` は `LegacySection`）。したがってこの絞り込みは現状ほぼ無風で、実質「上位 `top_k` のうち先頭 3 件」が渡る。**材料の質は retrieval の順位品質に直結する**ので、順位汚染は下書きの品質にそのまま出る（実測: 型番だけ一致する無関係記事が正解記事より高スコアになる事象あり）。絞り込みの形自体は、将来 `decide` が根拠を絞るようになったときに追随させるため維持する
- 生成失敗は評価全体を失敗させない（`null` を返して warn）。下書きは付加情報であり、これが落ちて回答可否判定まで失敗するのは本末転倒
- **途中で切れた下書きは `customer_reply_draft_truncated = true` で申告する**（生成上限に達したか＝上流の `stop_reason` が `max_tokens` か）。**切断を「短くなっただけ」と扱わないこと。** 理由は 2 つあり、どちらも切れた文面が完成品に見えることに由来する
  - **出口ゲートの統制が構造的に迂回されうる。** `egress_gate` は NG 語の**部分文字列一致**で判定するため、「絶対に治ります」が「絶対に治りま」で切れると**ゲートを通過する**。主張は読者に伝わるのに統制だけが外れる。上記「出口ゲートを必ず通す」は**通したこと**を保証するが、**切断後も有効であること**は保証しない
  - **末尾の但し書きが落ちうる。** 切れ目が句点の直後だと文面は完成して見えるが、日本語のビジネス文は結び・注意書き（「電源を切ってから作業してください」等）が末尾に来るため、**安全上の但し書きだけが欠けた案内**になりうる
  - **運用契約**: `decision.decision` が `allowed` のときに限り `hits` の原文と突き合わせて補ってよい。**`escalate` のときは補わない** —— サーバが意図的に渡さなかった本文で補完することは、回答してはいけないと判定した場面で答えることに等しく、判定そのものを無効化する。切れた下書きは破棄し、取り次ぐ旨だけを書く
  - 上限を上げる・切れたら再生成する等の自動回復は**現時点で採っていない**。デモでは切断自体が稀（escalate の下書きは短く指示している）で、シグナルを出して人が判断する形で足りると判断した

将来 client 側（チャットボットのバックエンド）が文面生成を担うようになったら、この下書きは不要になる。**その時点で kill switch を false に倒せば、本 spec の本来の構成に戻る。**

### 追記: 会話フロー v1.1（聞き返し・営業時間・希望時間帯、Issue #17）

`/api/reply` 経路に限り、応答決定を「即答 / 聞き返し（最大3ターン）/ 文脈化エスカレーション」の3値へ拡張し、営業時間案内と希望時間帯の受付を追加した。

**Issue #54 改訂**: 上記の初版は「聞き返しは第3層グレーに限定して許可する」としていたが、これは第1層（明示エスカレーションルール）マッチ時に情報不足でも問答無用で確定してしまい、担当者取次（`human-handoff`、binding=mandatory）のような「聞き返しループからの脱出手段」自体が聞き返しに吸収される自己矛盾と、hazard signal で stakes が上がるほど threshold も上がり危険度の高い事象ほど聞き返しに倒れて確定が遅延するという反転を生んでいた（reviewer 一次レビュー Critical 1）。現行の契約は次のとおり: 第1層は `rule.binding` で分岐し、`binding = mandatory`（担当者取次・安全事故・物理破損・工事リスク等）は従来どおり問答無用で聞き返しを許可しない。`binding = advisory`（契約・保証関連等）は第3層グレーと同じ `evidence_sufficient` 判定を適用し、マニュアル一致度が閾値未満なら聞き返しを許可する。第2層（禁止ドメイン）は変更なく常に不許可。第3層グレー（`InsufficientDirectness` / `UnknownAddedSignal`）は従来どおり常に許可。契約の正本は `server/src/harness/decision.rs::decide()` と `server/src/harness/mod.rs::clarification_allowed()`。

詳細（決定表・プロンプト制約・営業時間判定・case への状態追加）は `docs/superpowers/specs/2026-08-12-conversation-flow-v11-design.md` を正本とする。**MCP tool（`evaluate_answerability`）の入出力の形は変更しないが、`clarification_allowed` が返す値そのものは上記の契約変更の影響を受ける**（第1層 binding=advisory のケースで従来の false から true に変わりうる）。

### decision の構造（修正版）

```text
AnswerDecision
  Allowed { evidence: [...] }
  Escalate {
    reason            // permission_denied / regulated-or-safety / requires_human_approval
                      // / insufficient_directness / unknown_added_signal
    layer             // 1 / 2 / 3 のどこで確定したか
    route_to          // 第1層は固有、第2層は領域の受け皿、第3層は triage
    disclosure_scope  // 顧客に開示してよい情報の範囲（文面は client が生成）
    audit_required: true
  }
```

### evidence_sufficient の定義（修正版）

初版には定義が無く、最大の曖昧点だった。修正方針:

- **数では測らない**（「根拠が 3 件ある」は救いにならない。根拠が多いほど LLM は自信を持って誤答する）。測るのは **質問への直接性**（質問の条件をマニュアル記載 / known_resolution が正面からカバーしているか）。
- bool を返さず、**何が足りないか（missing）を返す純関数** にする。

```rust
enum Sufficiency {
    Sufficient,
    Insufficient { missing: Vec<EvidenceRequirement> },
}

// 同じ入力なら必ず同じ出力。LLM 非介在。単体テスト可能。
fn evidence_sufficient(req: &EvidenceRequirement, ev: &[Evidence]) -> Sufficiency
```

`Insufficient.missing` がそのまま `Escalate.reason` と「不足根拠: ◯◯」表示に直結し、エスカレーションが説明可能になる。

### 企業ごとの既定方針（policy で切替）

- `escalate_unless_answerable`（安全厳格型）: 第1層・第2層に当たらず、第3層で直接答えられないものは triage へ。健康食品など被害が大きい業態。
- `answer_unless_blocked`（寛容型）: 第1層・第2層の明示ブロックに当たらなければ答える。社内ヘルプデスク等。

同じエンジンで両方を表現する。第3層の直接性しきい値が実用性のダイヤル（厳格 = 直接記載のみ / 寛容 = 近い記載でも可）。

## Production Tool 方針

Production tool は全て Harness 経由で実行する。tool handler が直接 vegapunk / PunkRecord を検索・更新してはいけない。

### 初期 tool 候補

- `resolve_product`
- `search_manual`
- `get_section`
- `get_product`
- `search_past_cases`
- `search_known_resolutions`
- `evaluate_answerability`（3 層判定の入口）
- `record_answer_attempt`
- `record_answer_outcome`
- `record_operator_feedback`
- `create_escalation_event`
- `add_known_resolution`（担当者の新ルール追加 = GMR の進化）

### 例: `search_manual`

```text
1. request から actor を認証する
2. project_id を解決する
3. actor + project から AccessScope を算出する（A）
4. product_key が scope 内か判定する
5. Harness が schema / labels / sensitivity / tenant filter を決定する
6. vegapunk / PunkRecord を検索する（scope filter 注入済み）
7. 未許可 evidence を除外する
8. 質問を signal 集合に正規化する（LLM 抽出、取りこぼさない側に倒す）
9. 第1層 mandatory → 第2層 → 第1層 advisory → 第3層 の順に判定する（B、Rust）。選定済みの KR は第1層 advisory に同乗するか、第3層で回答する
10. 回答可能なら許可 evidence と audit id を、不可なら escalation decision を返す
```

## vegapunk / PunkRecord の取り扱い

PunkRecord 側の Step 1 実装方針は別紙『PunkRecord Step 1 前方互換設計』で確定済み。本書は製品（MCP）層を定め、PunkRecord への要求は同設計の範囲に従う（推測しない）。

**格納と駆動を分ける（初期方針の改訂）**:

- **格納は Step 1 からグラフネイティブ**。known_resolution を製品側 RDB や JSON 属性に畳んで持つのはアンチパターン（別紙 §7-2, 7-3）。`KnownResolution` node type + `Signal` 第一級ノード + `HAS_SIGNAL` 辺 + `BECAUSE` 辺（traceable_pairs）として PunkRecord に置く。
- **駆動（L のモチーフ昇華・Λ の判例固定・GMR の Δ抽出）は後段**。Step 1 の照合は「Signal 一致 → HAS_SIGNAL 逆辺で KnownResolution を引く」または「signal テキストの embed 近傍」の 2 経路のいずれでも動く。能力向上を担うのは人間検証ループであり、L/Λ/Δ は効率化レイヤのため後段でよい——この結論は変わらない。変わったのは「格納形式まで素朴にしない」こと。格納をグラフで持てば、後段の L/Λ/GMR は加算操作になり、データ移行が発生しない。

## 非採用

- MCP を GraphRAG の薄い wrapper として扱う。
- 認可・回答可否・エスカレーションを MCP 外部の任意レイヤだけに任せる。
- 権限ごとに MCP endpoint / MCP server を分けることを主設計にする。
- LLM に「回答可否 / エスカレーション要否 / ルーティング先」という結論を出させる（抽出は可、判断は不可）。
- client から渡された `schema` / `tenant_id` / `allowed_labels` / `sensitivity` をそのまま信用する。
- アクセスできない情報を取得してから回答生成時に隠す。
- 過去回答文を無条件に正解として再利用する。
- 第1層・第2層（禁止線）に GMR / メモ化を適用する。
- `search_known_resolutions` とホームセキュリティアドバイザ自身の KR 照合（`match_advisor_known_resolution`）で、条件が増える方向（既存ルールに未知の追加 signal が乗った質問）の既存ルールを再利用する（この 2 経路は厳密な集合照合を保つ。アドバイザの CS サポートモードは `evaluate` を通る。`evaluate` の KR 選定は残余 signal を許し、LLM の適用可否判定を必ず通す。S1-3 参照）。
- `evidence_sufficient` を「根拠の数」で判定する。
- `evidence_sufficient` を Cedar 等の認可エンジンで表現する。
- 第3層のホワイトリスト（答えてよい質問の事前列挙）を主設計にする。

## 既存サンプル実装由来として扱うもの

以下は既存実装から流用できる可能性があるが、Production CS MCP の前提ではない。採用する場合はプロダクション要件に合うよう明示的に再設計する。

- `sivira-cs-demo` という project id
- `SVR-HB100` などのサンプル商品データ
- fixture 日本語訳 / `manual.sample.json`
- `ingest_demo` / `verify_demo`
- 現行の product / document / section / spec 中心の schema
- 現行の `resolve_product` / `search_manual` / `get_section` / `get_product` の tool contract
- GCE 上の検証用 domain / deploy 設定

既存実装を参照してよいのは、構造や検証済み接続方法を確認する場合に限る。責務境界・認可・ノウハウ蓄積・エスカレーション設計は本書を正とする。

## 未決事項

- ~~認証方式: bearer token / JWT / session token / OIDC のどれを採用するか。~~ → 解決（2026-07-21）: OAuth 2.1 フェデレーション（`cs-support-mcp` が AS 兼 RS、内部で Google に委譲）。詳細は S1-11 追記および「AuthN 現状」節を参照。
- actor / tenant / role / entitlement の保存場所。
- AccessPolicy を PunkRecord に置くか、別の policy store に置くか。Cedar を入れる場合の policy 配置。
- PunkRecord の record model と vegapunk graph schema の境界。
- sensitivity / data label の分類体系。
- **signal の語彙**: どんな標準条件語（discoloration, foreign_substance, post_ingestion_symptom など）を持つか、粒度をどう決めるか。第1層ルール・第2層禁止領域・第3層 known_resolution・照合がすべてこの語彙の上に乗るため、次の最優先論点。
- known_resolution の昇格・降格しきい値（承認回数 / 却下率 / 承認者多様性の具体値）。
- 昇格 gate の運用（誰が承認するか、承認単位）。
- ~~第3層を素朴な事例で始め、いつグラフ化に移行するか~~ → 解決: 格納は Step 1 からグラフネイティブ、駆動（L/Λ/Δ抽出）のみ後段（別紙『PunkRecord Step 1 前方互換設計』）。
- escalation target の運用モデル。
- audit record の保存期間と検索権限。
- 既存実装から Production schema への migration 方針。

## 次に作るべき仕様

1. **signal の語彙仕様**（最優先。3 層と照合の共通土台）
2. `AccessScope` と `AccessPolicy` の型仕様
3. `known_resolution` の型仕様（signal 集合 / 適用条件 / 格付け / 承認カウント）
4. `AnswerDecision` / `Escalate` の構造仕様（layer / reason / disclosure_scope）
5. 第1層 `escalation_rule` / 第2層 `prohibited_domain` の宣言フォーマットと検証
6. signal 正規化（LLM 抽出）と照合（Rust 集合演算）のインターフェース
7. 昇格・降格を含む learning loop の sequence
8. 既存 tool を Harness 経由に変える実装計画

## 作業ルール

- Production CS MCP の議論・設計・実装に入る前に必ず本書を読む。
- 会話で結論が変わったら、同じターンで本書を更新する。
- 古い会話履歴より本書を優先する。
- 本書と `CLAUDE.md` が矛盾する場合は、Production CS MCP に関しては本書を優先する。
- ただし、言語、Python 禁止、Rust 優先、vegapunk API を推測しない、ローカル vegapunk を起動しない、Cloud Run デプロイ手順（`CLAUDE.md` の「Cloud Run デプロイ手順」節に従う）などの運用制約は `CLAUDE.md` に従う。

---

# Step 1 実装仕様（今回の着地）

本章は、Punk zero（予言の書・ADD）を将来フル取り込みする前提で、**今回実装する Step 1** の仕様を定める。範囲は資料の Step 1（決定論辞書＋保留＋来歴＋WORM の安全な最小 CS。暗示効能は保留へ）に対応する。

## S1-0. Step 1 のスコープ宣言

**今回作る（最小形で実装）**

- 案1 本体: 3 層判定 / known_resolution / AccessScope（Cedar 境界）/ evidence_sufficient / message_policy
- **会話層（最小）**: マルチターンの累積 signal 集合の維持・毎ターン累積集合での再判定・聞き返し。利用者が担当者でも会話は曖昧・小出しで来る前提（フェーズロードマップ章の不変条件を参照）。取次済み `/api/reply` のターンだけは `decide` の `question_signals` に今ターンの signal のみを渡す（S1-11 節の注記と `docs/superpowers/specs/2026-10-14-answer-after-escalation-design.md` §2）
- 追加 4 点（いずれも最小形）:
  1. **出口ゲート**（egress gate）: 決定論 NG 辞書 + abstain。暗示効能は保留に倒す（C′ 本体は次段）
  2. **stakes 3 段離散**: low / mid / high。第2層列挙漏れ（fail-open）を高 stakes 厳格化で拾う
  3. **source_authority**: 顧客訂正は永続層に書かない（学習汚染防止）
  4. **root_cause 2 値**: retrieval_miss は new ルール化せず検索改善へ

**今回作らない（器＝フィールド／関数境界だけ予約し、中身は次段）**

- C′ 含意判定本体 / Π 連続スコア合成 / CIRG フル（route 9 値）/ L と Λ の分離処理 / 共有-規制層・集団免疫 / 成果オラクルの KPI 帰属

**リプレイス回避の三原則（Step 1 実装の絶対制約）**

1. 判断ロジック（可否・stakes・訂正分類）を tool handler に直書きしない。すべて Harness 経由の関数境界にする。
2. known_resolution は素朴な Q&A ペアで作らず、PunkRecord のグラフ構造（`KnownResolution` + `Signal` ノード + `HAS_SIGNAL` 辺）で持ち、将来の基盤フィールド（CIS 互換）を最初から空で予約する（S1-3）。製品側 RDB に置かない。
3. 4 点は関数境界（`egress_gate` / `answerability_threshold` / `correction_intake`）として切る。中身が将来 Punk zero に差し替わっても呼び出し側を変えない。

本三原則は、PunkRecord 側の 5 不変条件（別紙 §1: I1 サーバ導出 scope / I2 グラフネイティブ / I3 加算のみ / I4 材料限定 / I5 provenance キー付き WORM）と対をなす。**役割分担: 判定・強制・ゲートは MCP（Punk zero 系譜）、格納・検索・scope 経路封鎖は PunkRecord（材料）**。MCP 側に格納の再実装を、PunkRecord 側に判定を、それぞれ持ち込まない（I4）。

将来の対応（この境界が何に育つか）:

| Step 1 の最小形 | 関数境界 | 将来差し替わる基盤機能 |
|---|---|---|
| 決定論 NG 辞書 + abstain | `egress_gate()` | C′ / Ψ / 決定論辞書（最終ゲート・egress 位置固定） |
| stakes 3 段離散 | `answerability_threshold()` | Π 連続変調（β_emit 較正） |
| source_authority 3 値分岐 | `correction_intake()` | CIRG classifier の source_authority 判定 |
| root_cause 2 値 | `correction_intake()` | CIRG classifier の root_cause 判定 |

## S1-1. パイプライン（Step 1 の確定フロー）

全 tool は Harness を通る。tool handler が直接 vegapunk / PunkRecord を触らない。

```text
MCP request（認証情報付き）
 ↓
[認証] actor 確定（authn。principal 種別もここで確定。JWT Claims.sub）
 ↓
[(A) 権限] resolve_scope(actor, project) → AccessScope（サーバ導出・deterministic）
           client が渡した tenant / label / sensitivity は破棄して上書き（I1）
           AccessScope = { allowed_schemas, max_sensitivity, label_allowlist } の構造化オブジェクト
           ※ Step 1 の実効 scope は allowed_schemas のみ（tenant=schema 隔離）。
             max_sensitivity / label_allowlist は構造予約（空・判定未使用）
           ※「認可 scope」（サーバ導出・常時無条件）と「query refinement」（source_type 等・client 供給可）は別概念。混ぜない
 ↓
[取得] 認可 scope を PunkRecord 検索に無条件 AND で push-down
       （LanceDB only_if 述語＝query 時点封鎖。後フィルタではない。tenant=schema は既存強制済み）
       manual / KnownResolution / past_case を検索
 ↓
[正規化] normalize_to_signals(question) → SignalSet
         （LLM 抽出。取りこぼさない側に倒す＝疑わしい語は signal を立てる）
 ↓
[(B) 3 層判定]  ← 先に止まった層で確定、後段は評価しない（第1層 advisory で KR が選定されたターンを除く。KR が同乗する。判定アーキテクチャ参照）
   第1層 mandatory の escalation_rule 照合 → マッチ: 固有ルーティングで確定
   第2層 prohibited_domain 照合 → 触れた: 領域の受け皿へエスカレーション
   第1層 advisory の escalation_rule 照合 → マッチ: 固有ルーティングで確定（選定済みの KR があれば回答を同乗）
   製品未特定（製品依存の問い合わせかつ製品未特定。依存の判定は抽出 LLM の product_dependent（今ターンの発話と直近の顧客発話の窓で判断。MCP 経路は今ターンのみ）、得られなければ累積 signal の語彙）→ KR Allowed・第3層より前に ProductUnidentified（Clarify。文面は LLM 生成・失敗時は既存の FALLBACK_CLARIFY_TEXT）で確定。詳細は docs/superpowers/specs/2026-08-12-conversation-flow-v11-design.md §10
       （/api/reply は製品参照を登録名称の照合で絞り、登録名称から 1 文字だけ違う表記は確認してから特定する。docs/superpowers/specs/2026-11-23-name-typo-confirmation-design.md）
   第3層 answerability
       stakes = classify_stakes(SignalSet, binding, owner)     // low/mid/high
       threshold = answerability_threshold(stakes)             // 3 段（将来 Π 連続）
       (a) 選定済みの known_resolution（signals ⊆ decide の signal 集合・LLM の適用可否判定を通過）→ 回答候補
       (b) manual 記載が質問に直接対応（直接性 ≥ threshold）→ 回答候補
       どちらでもない（グレー）→ エスカレーション（学習の入口）
 ↓
[回答生成] 回答候補 → draft 生成（AI 草案）
 ↓
[出口ゲート] egress_gate(draft) → pass / block / abstain    ← S1-4
   AI 製・人間製を問わず egress に座る（担当者の修正文もここを通す）
 ↓
[emit or escalate] pass: 応答を返す（Step 1 の利用者は担当者）
               block/abstain/グレー: エスカレーション応答（先と理由を提示。
               未検証の AI 草案を参考として添付可 — 担当者が検証・承認すれば
               known_resolution 登録＝知識蓄積。承認は蓄積の検証手段であり、
               誤答許容の根拠ではない。誤答は利用者を問わず NG）
 ↓
[記録] answer_attempt / audit_event（WORM）を書く
```

第1層・第2層に GMR / メモ化を適用しない（毎回フル評価）。known_resolution は第1層 mandatory・第2層をバイパスできない。この短絡順序自体が安全保証。

## S1-2. record type（Step 1）と格納先

付録B の 9 record type を採用し、格納先を確定する。**知識系は PunkRecord の node type（tenant schema 内・加算のみ）、監査は別建て WORM。**

| record type | 格納先 | 備考 |
|---|---|---|
| `known_resolution` | PunkRecord node `KnownResolution` | 詳細 S1-3。Signal ノード + HAS_SIGNAL 辺 |
| `escalation_rule`（第1層） | PunkRecord node `EscalationRule` | 属性: condition / owner / sensitivity / route ヒント。**判定はしない（材料のみ・I4）** |
| `prohibited_domain`（第2層） | PunkRecord node `ProhibitedDomain` | 属性: pattern / **binding**（stakes 判定が参照） |
| `support_case` / `answer_attempt` / `answer_evidence` / `operator_feedback` / `escalation_event` | PunkRecord（ingest。request_id を lineage として通す） | operator_feedback は correction_intake の feeder |
| `audit_event` | **別建て WORM ストア**（PunkRecord 無改修） | S1-8 参照。provenance キー付き構造化（I5） |

共有・規制系の知識（将来の共有-規制層行き）は tenant schema に混ぜない。`knowledge_class=regulatory` のものは別 node type / 別 schema に隔離して格納する（後で別認可ドメインに分離しても移行不要）。

## S1-3. known_resolution 型（フィールド予約込み・グラフ表現）

Step 1 で「使う」フィールドと、将来のために「予約する（空可）」フィールドを分けて定義する。予約フィールドを最初から持たせることで、将来の機能追加をデータマイグレーションでなく「空フィールドを使い始めるだけ」にする。

**グラフ表現（格納の正本）**: 論理型の `signal_set` は、PunkRecord 上では **JSON 配列属性に畳まず**、`Signal` 第一級ノード + `KnownResolution -[HAS_SIGNAL]-> Signal` 辺で持つ（I2。畳むとアンチパターン: 将来 L/Λ が辿れずデータ移行になる）。根拠は `KnownResolution -[BECAUSE]-> Rationale` 辺で結線し、traceable_pairs `{claim: KnownResolution, evidence: Rationale, edge: BECAUSE}` に追加する（将来 A / citation-at-generation が GetTraceableChain で辿る）。sensitivity / label は**ノード属性を正本**とし、ベクトル列にミラーして push-down に使う。

以下は MCP 層から見た論理型。グラフ属性とのマッピングは上記に従う。

```text
known_resolution {
  # --- Step 1 で使う ---
  id
  signal_set            : SignalSet            # 論理表現。正本は Signal ノード + HAS_SIGNAL 辺
  signal_specificity    : int                  # = |signal_set|。照合の優先度（多い＝具体的＝優先）
  applicability         : Applicability        # 商品/ロット/契約/時期など。人間が明示的に記述
  answer                : Text                 # OK 回答も NG 回答（廃棄案内等）も同枠
  scope                 : EvidenceScope        # (A) filter を通す。漏洩経路を塞ぐ
  source_authority      : {authoritative, non_authoritative}   # 昇格可否の分岐（S1-5）
  root_cause            : {knowledge_error, retrieval_miss}     # retrieval_miss は原則ここに来ない（検索改善へ）
  grade                 : {approval_required, auto_answer_audited, demoted}  # 格付け（昇格/降格）
  approval_count        : int
  rejection_count       : int
  approver_set          : [principal]          # 承認者多様性
  origin                : Origin               # どの escalation 起点か、誰がいつ

  # --- 予約（Step 1 は空/固定でよい。将来使う） ---
  binding               : {mandatory, advisory} = advisory       # 将来 Φ 拘束度。mandatory は自動校正で書けない
  registration_trigger  : {single_ruling, frequency} = single_ruling  # 将来 L/Λ 分離の器
  knowledge_class       : {regulatory, commercial} = commercial  # 将来 共有-規制層 昇格判定の器
  outcome_ref           : [KpiRef] = []        # 将来 成果オラクル帰属の器（Step 1 は空）
  # CIS 互換予約（error_axis / root_cause / owner / binding / direction / route）は
  # PunkRecord 側の KnownResolution / EscalationRule 属性としても予約済み（別紙 §3.2）。
  # 将来 CIRG の分類結果が reschema なしで書ける。
}
```

照合の駆動（Step 1 は 2 経路のどちらでも可・併用可）:

- グラフ経路: `Signal` ノード一致 → `HAS_SIGNAL` 逆辺で `KnownResolution` を引く（QueryNodes traverse）。L/Λ ネイティブ形。
- ベクトル経路: 質問 signal テキストを embed し `KnownResolution` / `Signal` の近傍取得（新オペレータ不要）。

`search_known_resolutions` とホームセキュリティアドバイザ自身の KR 照合（`match_advisor_known_resolution`）では、最終の適用可否は下の Rust 集合演算が決める（検索は候補出しにすぎない）。どちらの経路も照合前に `rules::exclude_known_resolutions` で `excluded_known_resolution_ids` の KR を除く（アドバイザは `match_advisor_known_resolution_excluding` が除く）。この一覧はアドバイザ（homesec schema）と support schema で共有する。アドバイザは homesec の KR に一致しない id の警告を出さない。一方、ホームセキュリティアドバイザのバイナリでは support schema（`[advisor] support_schema`）の harness も同じ一覧を適用し、support schema の KR に一致しない id ごとに警告を 1 回出す。そのため homesec の KR 向けの id は、support schema に同じ id の KR が無い限り、この support schema 側の警告の対象になる。この警告は想定どおりで、タイプミスの兆候ではない。運用者は homesec の id を homesec schema の KR で確認し、この警告だけを理由に id を外さない。`evaluate` の KR 選定は下の「`evaluate` の KR 選定」に従う。

照合アルゴリズム（Rust・決定論。`search_known_resolutions`・`match_advisor_known_resolution` の適用可否と、`evaluate` の第3層の理由判定）:

```text
match_known_resolution(question_signals: SignalSet) -> Option<known_resolution>:
  candidates = known_resolution のうち signal_set ⊆ question_signals を満たすもの
    ただし question_signals に、その候補が想定しない signal が残る場合は候補から除外
      （＝未知の追加条件があれば適用不可。包含方向のみ・条件増加で再利用しない）
  if candidates 空: return None            # → 第3層(b) or エスカレーション
  return candidates を signal_specificity 降順で 1 件（最も具体的な一致＝例外ルール優先）
```

軸の分担（前段の合意）:

- 軸1（表現ゆれ「変色≒色が変わった」の吸収）＝ `normalize_to_signals`（LLM）
- 軸2（条件増減「変色≠変色＋カビ」の区別）＝ `match_known_resolution`（Rust 集合演算。`search_known_resolutions`・`match_advisor_known_resolution`・`evaluate` の第3層の理由判定）。`evaluate` の KR 選定では、Rust 集合演算が候補（包含方向）を決め、残余 signal を含む適用範囲と質問への関連は LLM の適用可否判定が決める

`evaluate` の KR 選定（MCP `evaluate_answerability` を含む。正本は `docs/superpowers/specs/2026-10-17-hearing-first-escalation-design.md` §8）:

- 概要: `excluded_known_resolution_ids` を除き、`signals` が decide の signal 集合に含まれる KR（残余 signal は許す）を最大 3 件選び、LLM の適用可否判定（`kr_applicability`）で高々 1 件に絞る。蓄積 signal に含まれる危険 signal（取次後もターンをまたいで効く）・lexicon フォールバック・判定器未設定・判定失敗では選定しない。順位・失敗時の扱いは設計 §8。
- 第3層の理由: `decide` は `match_known_resolution` を、`UnknownAddedSignal` と `InsufficientDirectness` の選択にだけ使い、この呼び出しで KR を適用することはない。

## S1-4. 出口ゲート（egress_gate）

```text
egress_gate(draft: Text, ctx: EmitContext) -> {pass | block | abstain}
```

Step 1 の中身:

- **決定論 NG 辞書**（明示 NG 語の即ブロック。最終ゲート・不変）: マッチ → `block`
- **内部の呼び名・出典の言い回し**（`customer_leak_terms`、Issue #106）: 顧客向けの文に出してはならない語（「資料に」「マニュアル」「材料」「出典」「によると」「記載がありません」等）。マッチ → `block`。`block_terms` と違い、質問文の近接ヒット（S1-6 の stakes 判定、`near_hit`）には使わない。顧客が「資料を送ってください」と書いただけで stakes が high になるのを避けるため
- **暗示効能の扱い**: C′ 本体は未搭載。含意判定はしない。代わりに、暗示標榜のリスクがある領域（化粧品・健康食品の効果効能に触れる draft）は **答えず `abstain`（保留）に倒す**。「暗示を検出して通す」のではなく「疑わしきは出さない」。
- **egress 位置の固定**: AI 生成 draft も、担当者が修正・作文した outbound も、同一の `egress_gate` を通す（人間製も信頼しない）。
- **チャネル差**（Step 1 で分岐だけ用意）: `EmitContext` にチャネル種別 `{operator, customer_chat, customer_voice}` を最初から持たせる（Step 1 は operator 固定）。自動送信チャネル = ハードゲート（block/abstain を構造的に強制）。有人リアルタイム音声 = ゲートを座らせられないため勧告警告 + 事後 WORM/QA（`correction_intake` の feeder になる）。

将来: 中身が C′（含意 entailment 判定）+ Ψ に差し替わる。呼び出し側（パイプラインの emit 直前）は不変。

## S1-5. 訂正インテーク（correction_intake）

```text
correction_intake(event: CorrectionEvent) -> Routing
```

Step 1 で判定する軸（CIRG 6 判定のうち今回入れる 2 軸）:

- **source_authority**（最前段・決定論。principal 種別は authn 由来）:
  - `non_authoritative`（エンド顧客の「違う」）→ **永続層に書かない**。会話内修復のみ。known_resolution 昇格経路に入れない。永続昇格は「蓄積閾値 ∧ 権威確認」の二条件（Step 1 は昇格させない）。
  - `authoritative`（担当者/管理者）→ 昇格候補として次段へ。
- **root_cause**（2 値。訂正時に「正しい根拠がグラフ内に存在したか」を再検索して切り分け）:
  - `retrieval_miss`（正しい節はあったが引けなかった）→ **new ルールを作らず検索改善キューへ**（表記追加 / re-rank）。known_resolution を増やさない。
  - `knowledge_error`（正しい節が無い / 内容が誤り）→ known_resolution の追加候補（例外ルールの離散 insert）。

予約（Step 1 は判定しない・将来 CIRG フルで追加）: error_axis（内容正誤/NG/品質）、binding（mandatory/advisory）、direction、owner、route 9 値、横断昇格ゲート。`correction_intake` を単一の入口関数にしておき、将来ここに判定軸を足す（入口の位置は変えない）。

不変条件（Step 1 でも守る）:

- mandatory に触れる訂正は自動で書けない（binding=mandatory の prohibited_domain / known_resolution は人手のみ）。判定不能時は最保守（書かない / エスカレーション）。
- source_authority=non_authoritative はいかなる永続層へも書けない（最優先・例外なし）。

## S1-6. stakes 3 段（answerability_threshold）

```text
classify_stakes(signals, binding, owner) -> {low | mid | high}
  high  if binding == mandatory
        or owner == statutory
        or 決定論 NG 辞書に近接ヒット
        or prohibited_domain に近い（第2層の周辺）
  mid   if 一部の要注意 signal を含む
  low   otherwise

answerability_threshold(stakes) -> Threshold   # 3 段の階段関数
  high → 直接性しきい値を上げる（満たさねば escalate。列挙漏れの fail-open をここで拾う）
  mid  → 中間
  low  → 低い（直接記載があれば答える）
```

依存: `classify_stakes` は `prohibited_domain.binding`（mandatory 属性）を参照する。したがって Step 1 で第2層 `prohibited_domain` に `binding` フィールドを持たせることが前提（S1-2）。将来この階段関数が Π の連続変調に差し替わる。呼び出し側（第3層の可否比較）は「threshold を受け取って比較」のみで不変。

## S1-7. tool（Step 1）

付録B の 11 tool。すべて Harness 経由。

- `resolve_product` / `search_manual` / `get_section` / `get_product`
- `search_past_cases` / `search_known_resolutions`
- `evaluate_answerability`（3 層入口。stakes・threshold・egress 前判定を統括）
- `record_answer_attempt` / `record_answer_outcome`
- `record_operator_feedback`（correction_intake の feeder 入口）
- `create_escalation_event`
- `add_known_resolution`（authoritative ∧ knowledge_error のみ通す。例外ルールの離散 insert）

## S1-8. Step 1 完了の定義（Done 条件）

1. 3 層判定が短絡順序で動き（第1層 advisory で KR が選定されたターンを除く。KR が同乗する。判定アーキテクチャ参照）、第1・2層に GMR を適用しない。
2. egress_gate が AI 製・人間製の全 outbound（自動送信チャネル）を通し、NG 辞書ヒットを block、暗示リスクを abstain にする。
3. source_authority=non_authoritative の訂正が永続層に一切書き込まれない。
4. root_cause=retrieval_miss が known_resolution を増やさず検索改善キューへ回る。
5. stakes=high の質問が、第2層列挙に無くても直接性しきい値の上昇で escalate に倒れる。
6. known_resolution が S1-3 の予約フィールドを持って生成される（binding/registration_trigger/knowledge_class/outcome_ref が空でも存在する）。
7. 判断ロジックが tool handler に直書きされておらず、egress_gate / answerability_threshold / correction_intake が関数境界として独立している。
8. 全判定が audit_event（WORM）に残り、後から監査できる。WORM イベントは provenance キー付き構造（`event_id / timestamp / request_id / schema / generation / actor / used_scope / retrieved_node_ids[] / decision / route / governing_norm_ids[]`）で記録され、opaque blob になっていない（I5）。`request_id` は PunkRecord ingest の lineage と一致する。
9. client が渡した tenant / label / sensitivity が検索に到達せず、サーバ導出の認可 scope が全 PunkRecord 検索に無条件 push-down されている（I1。後フィルタが存在しない）。
10. `KnownResolution` の signal が JSON 配列属性でなく `Signal` ノード + `HAS_SIGNAL` 辺として格納され、`BECAUSE` 辺が traceable_pairs で辿れる（I2）。

## S1-9. Step 1 で先に確定が必要な事項（実装前）

**確定済み（別紙『PunkRecord Step 1 前方互換設計』で解決）**:

- 認証: JWT `Claims { sub, role, exp, iss }` が既存。principal 識別は `Claims.sub`。scope 導出は `sub → { allowed_schemas, max_sensitivity, label_allowlist }` のサーバ側写像（Step 1 は自明写像でよい。client 入力破棄の経路を必ず通す）。
- PunkRecord ingest / query 形式: schema+generation 必須・LanceDB only_if push-down・QueryNodes 属性フィルタ・request_id lineage が既存事実として確認済み。node type 追加は加算＝reschema 不要。
- known_resolution 等の格納先: PunkRecord node type（S1-2 / S1-3）。

**確定（PunkRecord 側スコープは別紙 §4「入れる」の範囲で固定。それ以上の改修はしない）**:

- (a) **sensitivity 軸は Step 1 では使わない**。Step 1 の隔離は tenant=schema のみ。したがって vector 列 `sensitivity` / `label` の追加・ingest payload 拡張・`build_lance_filter` 拡張は Step 1 タスクに含まれない（nullable 加算なので必要になった時点で非破壊に追加できる）。AccessScope の `max_sensitivity` / `label_allowlist` は構造体フィールドとして予約のみ（Step 1 は空・判定に使わない）。
- (b) **tenant は schema で表す**（別紙推奨どおり）。既存の query 時点隔離を流用。掛け持ちは将来 Broker の scatter-gather。
- PunkRecord 側 Step 1 タスク（確定）: ①scope 導出関数 + client 入力破棄経路、②node type 加算（KnownResolution / Signal / EscalationRule / ProhibitedDomain + HAS_SIGNAL / BECAUSE + traceable_pairs、CIS 互換フィールド予約）、③（推奨）EdgeDef attributes 宣言。以上。

**残る確定事項（MCP 側）**:

- **signal 語彙の初版**（化粧品・健康食品カテゴリに限定）: discoloration / foreign_substance / odor_abnormality / post_ingestion_symptom / skin_irritation / continue_use_question / efficacy_claim（暗示効能リスク）/ dosage_for_condition など。3 層・照合・egress の全てがこの語彙に乗る。**最優先。** 語彙は `Signal` ノードの `value` として格納される。
- 決定論 NG 辞書の初期エントリ（明示 NG 語）。提携 or 自前の切り分け。
- 第2層 prohibited_domain の初期領域リストと binding 付与（`ProhibitedDomain` ノードとして格納）。

## S1-10. PunkRecord 側 Step 1 との分担（別紙対応表）

| 本書（MCP 層）の要素 | PunkRecord 側の対応（別紙） | 区分 |
|---|---|---|
| AccessScope のサーバ導出・client 破棄（S1-1） | scope 導出関数新設 + 認可 scope 無条件 push-down（§3.1・I1）。**Step 1 は tenant=schema のみ・sensitivity 列追加なし** | PunkRecord: Step 1 で作る |
| known_resolution / Signal / 第1・2層ルールの格納（S1-2, S1-3） | node type 加算: KnownResolution / Signal / EscalationRule / ProhibitedDomain + HAS_SIGNAL / BECAUSE + traceable_pairs（§3.2） | PunkRecord: Step 1 で作る |
| CIS 互換フィールド予約（S1-3, S1-5） | 同名属性を node 属性として予約（§3.2） | PunkRecord: 予約 |
| audit_event の WORM（S1-8） | 別建て WORM・provenance キー構造（§3.3・I5）。PunkRecord 無改修 | MCP 側: Step 1 で作る |
| 3 層判定 / stakes / egress_gate / correction_intake | **PunkRecord には載せない**（I4: 材料/統制の分離） | MCP 側のみ |
| エッジ属性の来歴（将来 V/Y/Z/α） | EdgeDef attributes 宣言 + エッジカテゴリ（推奨・低コスト） | PunkRecord: 推奨追加 |

実装時の禁止リストは別紙 §7（アンチパターン 8 項）に従う。特に本書に直結するのは: client scope をそのまま使う（1）/ known_resolution を RDB に置く（2）/ signal_set を JSON 配列に畳む（3）/ PunkRecord に判定を載せる（5）/ WORM を opaque blob にする（6）。

## S1-11. 追記（2026-07-03 実装計画時の確定）

S1-9「残る確定事項（MCP 側）」および未決事項のうち、次を確定した。

1. **normalize_to_signals は LLM 抽出（lexicon との和集合・lexicon フォールバック）を実装する（2026-07-13 改訂）。**
   - Step 1 時点（2026-07-03）では決定論 lexicon のみを積んでいたが、本改訂で `HybridExtractor`（`server/src/harness/extraction.rs`）を実装し S1-1 本文（LLM による signal 抽出）に準拠させた。パイプライン呼び出し側（`evaluate_answerability` / `root_cause_probe`）は `AsyncSignalExtractor` trait 経由に変わったが、判定入力の形（`SignalSet`）は不変。
   - 抽出は「lexicon.normalize()（決定論・語彙閉集合の表層一致）→ LLM が設定されていれば追加で分類を依頼 → LLM が返した signal 名を lexicon の語彙（`contains_signal`）で検証したものだけを採用 → 両者の和集合」で行う。語彙外の signal 名は破棄する（3 層判定・admission のどちらにも語彙外 signal を漏らさない）。
   - LLM のプロンプトは語彙の閉集合分類として設計され、判断に迷う・語彙で表現できない安全/契約/法務上の懸念がある発話には catch-all `unclassified_risk`（llm_only signal。lexicon には表層一致では登録せず、語彙・分類にのみ存在）を返すよう指示する（取りこぼさない側に倒す）。
   - LLM が未設定（`config.llm.enabled = false`）のときは lexicon 単独（`ExtractionMode::LexiconOnly`）。LLM 呼び出しが失敗した場合は lexicon 単独の結果にフォールバックする（`ExtractionMode::LexiconFallback`。判定は必ず何らかの signal 集合で走らせ、LLM 不達を理由に判定不能にはしない）。LLM 分類に成功した場合は `ExtractionMode::Hybrid`。
   - 決定論 lexicon は安全床・オフライン動作・API キー不要の dev 経路として残す。既知の限界（辞書外表現の取りこぼし）は、(a) 第2層照合が signal だけでなく raw text パターンにも当たること、(b) LLM 抽出が語彙内の追加 signal を拾うこと、(c) Step 1 の利用者が担当者でありグレーは必ずエスカレーションに倒れること、の 3 点で吸収する。
   - どの経路で抽出したか（`extraction_mode`: `lexicon_only` / `hybrid` / `lexicon_fallback`）は WORM 監査（`AuditDraft.extraction_mode`、加算フィールド）に記録し、`evaluate_answerability` の応答にも同値を返す（監査可能性・運用時のフォールバック頻度の可視化）。
2. **MCP の actor 認証は JWT HS256 + config actor 表とする。**（**2026-07-21 更新: 本方式は撤去済み。下記「AuthN 現状」参照。**）
   - `Authorization: Bearer <JWT>` を HS256 共有鍵（env / file から注入。設定ファイルに平文を置かない）で検証し、`Claims { sub, role, exp, iss }` を得る。
   - `Claims.sub` → config の actor 表（role / allowed_schemas）で AccessScope を自明写像する（サーバ導出・I1）。
   - JWT secret 未設定時は config の `default_actor` に明示ログ付きでフォールバックする（ローカル開発専用。GCE では secret 必須）。
3. **会話層の累積 signal 集合はサーバ側で `support_case` に永続する（2026-07-03 追加）。**
   - `evaluate_answerability` は `case_id` を受け取り（無ければ新規 `support_case` を作成）、当該 case の累積 signal 集合をサーバ側で維持する。MCP `evaluate_answerability` の判定は常に「累積 signal 集合 + known_resolution」に対して行う。`/api/reply` 限定で、取次済みのターンには累積集合での再判定の例外がある。対象と理由は `docs/superpowers/specs/2026-10-14-answer-after-escalation-design.md` §2 を正本とする。
   - client から prior signals を受け取らない。累積集合を client 供給にすると hazard signal の欠落（改変）で誤マッチし得るため、I1 と同じ入力不信原則を会話層にも適用する。
   - 格納は `support_case -[HAS_SIGNAL]-> Signal` 辺（I2 準拠・グラフネイティブ）。
   - 聞き返し（clarification）は会話層の第一級行為として、判定結果に `clarification_allowed` を決定論で付与し、文面生成は client に委ねる（message_policy 原則）。**Issue #54 改訂**（詳細は上記§「追記: 会話フロー v1.1」参照）: 第3層 insufficient_directness / unknown_added_signal は常に true。第1層は `binding = advisory`（契約・保証関連等）かつ情報不足のときのみ true、`binding = mandatory`（担当者取次・安全事故等）は常に false。第2層（禁止ドメイン）は常に false。
4. **grade（昇格・降格）は Step 1 から運用し、しきい値は config 駆動とする（2026-07-03 追加）。**
   - 昇格条件（approval_required → auto_answer_audited）: 承認回数 ≥ N ∧ 承認者多様性 ≥ M ∧ 却下率 ≤ r。降格条件: 却下数 ≥ K で approval_required へ戻す。判定は決定論の純関数 `regrade`。
   - N / M / r / K の具体値は S1-9 のとおり未決のため config（`[harness.grading]`）で注入し、初期値は N=3, M=2, r=0.2, K=2 の仮置きとする。**業務確認で確定させること。**
   - Step 1 の利用者は担当者のため、`auto_answer_audited` でも応答セマンティクスは変わらない（担当者に直接応答）。grade は Step 2 の「顧客直に即答してよいか」の判定材料として蓄積する。

### AuthN 現状（2026-07-21 更新、実測済み）

- **AuthN = OAuth 2.1 フェデレーション**。`cs-support-mcp` 自身が**認可サーバ（AS）兼リソースサーバ（RS）**として動作し、内部で Google（`accounts.google.com`）に委譲する。無トークンアクセスは `401` + `WWW-Authenticate: Bearer resource_metadata="…/.well-known/oauth-protected-resource/{project_id}/mcp"` を返し、`GET /.well-known/oauth-protected-resource/{project_id}/mcp` が `200` でリソースメタデータを返す。`authorization_servers` は **Google ではなくこのサービス自身**（`https://{public_host}`）。`/.well-known/oauth-authorization-server` は **200 が正常**（RFC 8414 AS メタデータ）。**旧記述の「404 が正常」は撤回**。
  - **AS を自前化した理由**: Google は RFC 7591 の DCR（動的クライアント登録）に対応していない。認可サーバを Google 自身にすると、claude.ai は利用者ごとに Google の Client ID / Secret を詳細設定へ手入力させる必要があり、CS 担当者に配れず、かつ Client Secret がクライアント側に置かれて秘密として成立しない。現行は Google の client_id / secret をサーバ側 env（`CS_SUPPORT_GOOGLE_OAUTH_CLIENT_ID` / `CS_SUPPORT_GOOGLE_OAUTH_CLIENT_SECRET`）に閉じ込め、claude.ai は MCP endpoint の URL のみで接続できる。
  - **経路**: `claude.ai --DCR/authorize/token--> cs-support-mcp (AS) --authorize/token--> Google`。実装は `server/src/oauth/authserver.rs`（`/oauth/register` `/oauth/authorize` `/oauth/callback` `/oauth/token`）、署名・封緘基盤は `server/src/oauth/signing.rs`。
  - **トークンは自前発行しない（2026-07-22 方針転換）**: 一時期この AS は自前のアクセス/リフレッシュトークンを署名付きで発行していたが、デモという位置づけに対し寿命・失効・鍵管理を自前で抱える設計が過剰と判断され撤回した。現行は **Google が発行したトークンをそのままクライアントへ渡す**。`authorization_code` グラントは Google の `access_token` / `refresh_token` / `expires_in` をそのまま返し、`refresh_token` グラントはクライアントから来た refresh_token を **Google の token endpoint へ中継**して応答をそのまま返す（`client_secret` はサーバ側から添える）。リクエスト経路の Bearer 検証も `GoogleTokenVerifier`（tokeninfo 照会）へ戻した。AS が引き受けるのは **DCR の成立**の 1 点だけである。confused deputy 対策は redirect_uri の許可リストで行う(下記「redirect_uri の許可リスト」参照)。
  - **失効手段はこちらに無い**: 発行済みトークンの台帳も失効リストも持たないため、個別失効・一括失効のいずれもこのサーバでは行えない。失効は Google 側（アカウントのアクセス権限管理）で行う。Google 側の停止・取消は、リクエスト経路の tokeninfo 照会（キャッシュ TTL 分の遅延あり）とリフレッシュ中継の両方で拒否に変わる。
  - **署名鍵はプロセス限り（env / Secret Manager から読まない）**: 署名が必要なのは client_id（DCR 登録）・state・認可コードだけになった。改竄されると `redirect_uri` の書き換えによる認可コード横取りや、任意 identity の認可コード偽造が成立するため署名自体は残す。鍵は **起動時に OS CSPRNG から 32 バイトを生成してメモリに保持する**（`SigningKey::generate`）。env も Secret Manager も使わないため、鍵の運用作業は存在しない。
  - **再起動時の影響範囲**: 進行中のログインフロー（state / 認可コード、最長 600 秒）と DCR 登録は無効になる。DCR は claude.ai が再登録すれば自動的に回復する。**アクセストークンとリフレッシュトークンは Google 発行なので、再起動しても利用者はログアウトしない。** これが自前発行を廃止したことの直接の利点であり、鍵を使い捨てにできる根拠でもある。
  - **ステートレス設計**: Cloud Run は `maxScale=1` かつ `minScale` 未設定でゼロスケールするため、インメモリ状態はアイドルのたびに消える。外部ストア（Firestore / Redis）は追加せず、DCR 登録・state・認可コードを**署名付きの値そのものに埋め込む**。
  - **上流の秘密を運ぶブロブは暗号化する**: 認可コード（**Google の access_token と refresh_token を運ぶ**）と **state**（AS 用の PKCE verifier を運び、Google の authorize URL にクエリとして載る）は、HMAC 署名に加えて **ChaCha20-Poly1305 で封緘**する（`SigningKey::seal` / `open`）。署名だけのブロブは base64 された平文であり、通り道にいる誰でも中身を読める。認可コードはクライアントの `redirect_uri` へ**クエリ文字列として**渡る（ブラウザ履歴・Referer・中間ログに残る）ため、自前トークン発行をやめて Google のトークンを運ぶようになったことで、この経路の危険度はむしろ上がった。暗号鍵は署名鍵からドメイン分離文字列付き HMAC で派生させ、追加の env は設けない。nonce は毎回 OS CSPRNG から生成する。
  - **PKCE**: クライアント側は S256 必須（`plain` は拒否）。AS 自身も Google に対して PKCE を使う。`redirect_uri` は DCR 登録値との**完全一致**のみ許可（前方一致・部分一致は不可）。
  - **redirect_uri の許可リスト（confused deputy 対策、2026-07-22 改訂）**: `/oauth/register` は無認証で、redirect_uri を無制限に受理すると攻撃者が自分のクライアントを任意ホストの `redirect_uri` で登録し、本サービスを信頼する利用者を authorize URL へ誘導するだけで認可コードを自分側へ受け取れる（Google が見せる同意画面は本サービスに対するものであって、動的登録された下流クライアントの素性を示さない）。これを防ぐため、`is_acceptable_redirect_uri`（`server/src/oauth/authserver.rs`）が DCR 登録時点で redirect_uri をホストで絞る。`https` は `claude.ai` への**ホスト完全一致**でのみ許可し（`ends_with` のようなサフィックス一致にすると `evil-claude.ai` のような別ドメインが通るため使わない）、`http` は loopback（`localhost` / `127.0.0.1` / `[::1]`、ポートは任意）のみ許可、それ以外は拒否する。**一時期はこれを自前の同意画面（`/oauth/consent`）で塞いでいたが、許可リスト導入により配送先が閉じたため撤去した**（撤去理由・設計は `docs/superpowers/specs/2026-07-22-restrict-redirect-uri-design.md`）。`callback` は Google の identity 確定後、同意画面を経由せずその場で認可コードを発行してクライアントの `redirect_uri` へリダイレクトする。**注意**: このサーバから動的登録クライアントへのリダイレクト（2 段目）は、Google Cloud Console 側の redirect_uri 登録（`https://<host>/oauth/callback`、1 段目のみを守る）では一切守られない。守っているのは `is_acceptable_redirect_uri` のみ。
  - **ログインごとに Google の同意画面が出る（仕様）**: `prompt=consent` を常に付けるため既存同意済み利用者にも毎回出る。`access_type=offline` だけでは同意済み利用者に refresh_token が返らず、下記の失効伝播が成立しないため。運用者が「毎回出るのは故障」と誤解しないこと。
  - **上流失効の伝播とエラー分類**: `refresh_token` グラントは毎回 Google の token endpoint へ中継されるため、**Google が拒否すればこちらも拒否する**。中継に変わってもエラー分類は維持する —— fail closed の分類は **「失効したと確信できる場合だけ拒否する」**方針で決める。`invalid_grant` を返すと OAuth クライアントはリフレッシュトークンを破棄する＝利用者が再ログインを強いられるため、判断が非対称である。**`invalid_grant` を伴う 400 / 401 だけが `invalid_grant`**。**429 / 408 / 5xx / 到達不能 / 本文不正、および `invalid_client` 等を伴う 400 / 401（＝こちらの設定不備）、その他の 4xx はすべて `503`**（`Retry-After` が示されていればクライアントへ転送する。こちらでスリープして待つことはしない ―― `maxScale=1` のインスタンスを掴んだまま待つと、避けたい飽和を自分で起こすため）。**429 を失効として扱わないのが要点**で、扱うと Google の一時的な流量制限だけで利用者が一斉に再ログインさせられる。同様に `invalid_client` を失効と区別することで、`client_secret` の設定ミス 1 つで全利用者のセッションを壊さない。Google が refresh_token を返さなかった場合はクライアントにも refresh_token を渡さず access_token のみ返す（期限切れ後は再認可に落ちる）。Google が `expires_in` を返さなかった場合は短い値（600 秒）を仮定して申告する（長く仮定すると「切れているのに使い続けて 401」になるため、早めのリフレッシュに倒す）。`expires_in` は認可コードの発行から token 交換までの滞留分を差し引いてクライアントへ返す。
  - Google のアクセストークンは OAuth クライアント宛てです。`resource` は設定済み project の入力検証に使います。project が複数の場合は指定が必須です。管理 API と MCP では別途、リクエスト先の schema に対する担当者登録を毎回照合します。
  - **state も単回使用にする**: `Blob::State` は `jti` を持ち、`callback` の入口（**Google を叩く前**）で消費する。`/oauth/register` も `/oauth/authorize` も無認証なので、state が再利用可能だと、認証情報を持たない相手が有効な state を 1 つ入手するだけで `callback?state=<有効>&code=<任意>` を `STATE_TTL_SECS`（600 秒）にわたり任意レートで送り、**こちらから Google の token endpoint への外向きリクエストを無制限に発生させられる**。結果として (a) Google がこの OAuth クライアントをレート制限すれば、失効伝播の要である上流照会が他人の濫用で止まる（上流キャッシュで塞いだのと同じ状態が、クレデンシャル不要のより低いコストで成立する）、(b) `maxScale=1` かつ外向き timeout 5 秒のため、少数の並行 callback でインスタンスを飽和させ MCP endpoint ごと停止させられる。Google がエラーを返した経路でも state は消費する（フローが終了しているため再利用させる理由が無い）。
  - **単回使用の担保は best-effort**: 使用済み state・認可コードの jti 集合はプロセスメモリにのみ持つ。`maxScale=1` によりプロセス生存中の再利用は確実に弾けるが、コンテナ再起動をまたぐと弾けない。残存窓はコードの寿命 60 秒に限られ、かつコードは PKCE の `code_verifier` に束縛されるため、すり抜けても正規クライアント以外は交換できない。**使用済み記録は「記録時刻 + 固定窓」ではなく、そのブロブ自身の `exp` まで保持する**。固定窓（旧実装は `CODE_TTL_SECS` = 60 秒）だと、それより寿命の長かった旧・自前同意ブロブ（`/oauth/consent` ごと撤去済み。当時の寿命は 300 秒）が t=60..300 の窓で再利用でき、しかも消費は `action` 判定より前に行われるため**一度「拒否」した同意をブラウザバックして承認に覆せた**。ブロブ自身の `exp` を保持することで、TTL の異なる種別が増えてもこの不整合は再発しない。**OAuth 2.1 への非準拠点（意図的）**: OAuth 2.1 は認可コードの再利用を検出した際、そのコード由来の発行済みトークンを失効させることを求めるが、トークンが署名付きの自己完結値で台帳も失効リストも持たないため、**再利用を検出しても既発行トークンを取り消せない**。できるのは 2 回目以降の交換を拒否するところまでで、緩和はコードの寿命 60 秒と PKCE 束縛に限られる。**自前トークンを廃止した現在、この非準拠は Google 側の問題になっている**（発行主体が Google なので、失効も Google 側でしか行えない）。解消には外部ストアが要る。
  - **DCR は登録の合計サイズにも上限（2KB）を課す**。件数（10）と 1 件あたりの長さ（2048）だけでは、登録が client_id（base64 で約 1.35 倍）→ 封緘 state（さらに約 1.35 倍）と二重に増幅されて authorize URL に載る経路を制御できない。実測で合計 4KB の登録は authorize URL を 9399 バイトまで押し上げ、実用的な上限（おおむね 8KB）を超えて**そのクライアントのログインが恒久的に失敗する**。登録時点で弾き、原因が authorize のリダイレクト先で初めて現れる事態を避ける。
  - **キャッシュ抑止**: RFC 6749 §5.1 に従い、トークン応答・エラー応答に `Cache-Control: no-store` / `Pragma: no-cache` を付ける。
  - **クライアント指紋（`client_fp`）は発行ログにのみ残す**。「どのクライアント経由の操作か」を監査で切り分けるための短い識別子（client_id の SHA-256 先頭 16 桁。秘密ではない）。旧実装はこれをアクセストークンにも載せていたが、Google 発行のトークンには載せられないため、**現在はトークンからではなく `/oauth/token` の発行ログから辿る**。
  - **クライアント登録の期限は authorize とリフレッシュの両方で検証する**。上流トークンは不透明で期限も分からないため、こちらが課せる期限はクライアント登録の有効期限（90 日）だけになった。`authorize` にだけ課していると、登録失効後もそのクライアントが Google のリフレッシュを中継させ続けられる。
  - **`authorize` の入力検証**: `code_challenge` は S256 の形（base64url 43 文字・パディング無し）を入口で検証する。`state` は 1 KiB を上限とする（署名対象ブロブとリダイレクト URL のクエリに載るため）。
  - **DCR 登録には 90 日の有効期限がある**（`Blob::Client` の `iat` を検証）。登録簿を持たないステートレス設計では個別失効ができないため、期限で自然に切れるようにしている。claude.ai は再登録で回復する。`redirect_uris` は 10 件・1 件あたり 2048 文字、`client_name` は 256 文字を上限とする。
  - リクエスト時の Google Bearer は `GoogleTokenVerifier` が検証します。対象 OAuth クライアント、検証済みメール、安定した主体 ID（`sub`）を確認します。認証を通過した利用者の役割は担当者名簿で決まります。

#### Google 担当者の登録・変更・削除

管理 API（`/{project_id}/admin/api` と単一 project 時の `/admin/api`）と `/{project_id}/mcp` は、既存の vegapunk 上の `cs-support-access` を毎回読みます。管理画面の静的ファイルには担当者・案件データを含めません。社外の Google アカウントも同じ手順で個別に登録できます。

1. 初回は運用管理者が vegapunk の `CreateSchema` に `name=cs-support-access` と `schemaYaml`（リポジトリの `schema/cs-support-access.yml` の全文）を渡します。CS 実行用の接続からこの schema の `QueryNodes` が許可されていることを確認します。名簿の書き込みは信頼する運用管理者に限ります。CS の管理 API や MCP に名簿の編集機能はありません。
2. 対象者の Google ログインで検証した `sub` を本人と照合し、対象 project の `[[projects]].schema` と役割を決めます。過去のメールアドレスから `sub` を推定しません。管理画面の閲覧担当は `operator`、訂正を承認する担当者は `supervisor`、管理者は `admin` です。
3. `UpsertNodes` で下記のノードを登録します。役割の変更時にも同じ ID を使います。対象者のメールアドレスや Google トークンを名簿に保存する必要はありません。

```json
{
  "nodes": [{
    "id": "cs-support-access:gen1:GoogleActor:<project_schema>/<google_sub>",
    "type": "GoogleActor",
    "attributes": [
      {"key": "actor_id", "value": "google-sub:<google_sub>"},
      {"key": "project_schema", "value": "<project_schema>"},
      {"key": "role", "value": "<operator|supervisor|admin>"}
    ]
  }]
}
```

4. 利用終了時は `DeleteNodes` の `ids` に登録時の ID を渡します。ロール変更・削除後は同じログインの次のリクエストで確認できます。削除後、または別 project だけに登録した担当者からの `GET /{project_id}/admin/api/threads` は 403 です。
5. 外部に公開する前に、登録済み担当者の閲覧、未登録者の 403、閲覧担当の訂正の 403 を確認します。名簿の読み取り障害、登録の重複、役割の欠落・不正では 503 を返します。無効な Google トークンや未ログインは 401 です。公開後も担当者登録の追加・削除に CS の再デプロイは不要です。

`cs-support-access` は業務用 project の schema として指定できません。LINE 等の回答 API はエージェント別のトークンと固定のサービス主体で動作します（「初版の実装（2026-11-30）」）。

### OAuth AS の残存リスク（2026-07-21、意識的に受容したもの）

以下はレビューで指摘され、**対応しないことを判断した**項目である。「気づいていない」のではなく「アプリ層では解けない、または複雑性に見合わない」と整理した結果なので、環境（前段の防御・スケール設定）を変える際は必ず読み直すこと。

- **`/oauth/authorize` は無認証・回数無制限であり、素の DoS を防げない。** `register` → `authorize` は Google を叩かずに応答するため、攻撃者は任意レートで state を発行させられる。アプリ層で消せない理由は 3 つ: (1) `maxScale=1` かつインメモリ状態はゼロスケールで消えるため、レート制限の記録が保たない、(2) Cloud Run の前段ではクライアント IP を `X-Forwarded-For` 経由でしか得られず、偽装可能な値に基づく制限は攻撃者に効かない一方で NAT 配下の正規利用者を巻き込む、(3) 上限を設ければ設けたで、それ自体が正規ログインの拒否に転化する。**対応は Cloud Armor など Cloud Run 手前の信頼できるレイヤーで行うこと。** アプリ側で担保しているのは「攻撃者のリクエスト数に対して防御側コストが線形を超えないこと」までであり、その線形性は使用済み jti 集合の上限と刈り取りの償却（`MAX_USED_JTIS` / `PRUNE_THRESHOLD`）が支えている。
- **使用済み jti 集合が満杯のときは fail closed で新規ログインを拒否する。** 単回使用を担保できない状態でブロブを通すより、その要求を拒否する方を選んだ。代償として、集合を埋められると**正規のログインを妨害できる**（可用性の低下）。ただし単回使用の回避やトークン偽造には繋がらない。可用性側の防御は上記のとおり前段の領分である。
- **上流呼び出しの single-flight（同時リクエストの集約）は実装しない。** `maxScale=1` かつ上流リフレッシュキャッシュの TTL が 60 秒で、キャッシュミスが並行して重なる窓が狭く、集約機構の複雑性に見合わないと判断した。
- **`/oauth/callback` の一時障害は再試行できない。** state は Google を叩く前に消費される（増幅対策）ため、上流が一時的に失敗すると同じ callback URL では再開できず、利用者は認可フローをやり直す必要がある。単回使用と再試行可能性を両立させるには消費済み state に対する上流交換結果の短期保存が要り、増幅を防ぐという単回使用の目的に対して複雑性が見合わない。エラー応答（`temporarily_unavailable`）の文言でやり直しが必要である旨を明示している。
- **時刻源の統一は `authserver.rs` 内に限る。** `verifier.rs` のトークン単位キャッシュは `Instant`（実時計）のままで `Clock` を注入できず、期限切れをテストで固定できない。許容理由は、`refresh_upstream` が毎回新しい Google access token を検証するため**このキャッシュは同経路では原理的にヒットしない**こと。副作用として、上流リフレッシュキャッシュの TTL 経過後のリフレッシュは Google への 2 往復（token endpoint + tokeninfo）になる。

#### 運用手順: リフレッシュが 503 を返し続けるとき

`invalid_grant` 以外の 4xx（典型的には `invalid_client`）は、利用者のセッションを壊さないために `503 temporarily_unavailable` へ倒している。この設計上、**クライアントは再認証の合図を受け取れず 503 を再試行し続ける**。自前トークンを廃止した現在、リフレッシュトークンは Google 発行で既定では期限切れしないため、**自然回復は期待できない**。したがって 503 の継続は運用者が介入すべき信号である。

1. Cloud Logging で `google refused the upstream refresh for a reason that is not a revocation` の `tracing::error!` を確認する（`oauth_error` フィールドに `invalid_client` 等が出る）。
2. **`CS_SUPPORT_GOOGLE_OAUTH_CLIENT_ID` / `CS_SUPPORT_GOOGLE_OAUTH_CLIENT_SECRET` が Google Cloud Console の現行値と一致しているかを確認する。** client_secret のローテーション・失効がこの状態の最頻の原因である。
3. 一致していない場合は Secret Manager の値を更新して再デプロイする。利用者側の操作は不要で、次のリフレッシュから回復する。

### 実装状況（2026-07-04）

- MCP 側 Step 1（Harness / 3 層判定 / 会話層 / egress / correction / grade / WORM / 12 tool / 加算スキーマ / ingest_rules CLI）を実装し `main` にマージ済み。ユニットテスト全件・fmt・check 通過。codex レビュー 6 ラウンド PASS、Copilot レビュー 8 ラウンド対応済み。
- 加算スキーマ・第1層ルール 2 件・第2層領域 2 件・サンプルマニュアルを `vegapunk.local:6840`（gRPC）の `sivira-cs-demo` に投入済み（純加算）。
- **S1-8 Done 条件の実機 E2E 突合: 完了（2026-07-08）**。稼働中の vegapunk gRPC backend + JWT 認証つきローカル MCP（`127.0.0.1:3443`）に対して全項目確認:
  - 条件1 3 層短絡: 第1層（post_ingestion_symptom→safety_team / skin_irritation+continue_use_question→dermatology_liaison）・第2層（raw text「飲み合わせ」→medical_escalation_desk）・第3層で確定
  - 条件2 egress: pass / block（必ず治ります）/ abstain（症状が改善）
  - 条件3 non_authoritative 非永続: customer 訂正は conversation_only、operator_feedback ノードは operator 分のみ永続
  - 条件4 retrieval_miss: 検索改善キューへ追記され known_resolution は増えない
  - 条件5 stakes=high fail-open: 第2層に無い NG 近接語「治る」で threshold 0.95 に上がり escalate
  - 条件6 予約フィールド: KR ノードに binding/registration_trigger/knowledge_class/outcome_ref/error_axis が存在
  - 条件8 WORM: 38 イベント全行で provenance キー完備・hash chain INTACT・read tool 含む全 tool 記録・KR 由来 allowed に governing_norm_ids
  - 条件9 認証/scope: 未登録 sub / role 不一致 / 署名改竄 / 期限切れ / ヘッダ無しを各理由で拒否、tool スキーマに scope 系フィールド漏れなし
  - 条件10 グラフ格納: KR→HAS_SIGNAL→Signal、KR→BECAUSE→section、Signal 第一級ノード、KR に signal_set 属性なし（I2）
  - ロードマップ遵守事項: マルチターン累積再判定（変色→+カビで unknown_added_signal 自動エスカレーション）、grade 昇格（resolved×3・承認者 2 名→auto_answer_audited）・降格（wrong_answer×2→demoted）、GMR 進化（例外ルール「変色+カビ→廃棄」追加で具体ルール優先）
- 残: signal 語彙 / NG 辞書 / grading しきい値の業務レビューによる確定。UpsertNodes は read-merge-write 済みで merge/置換いずれのセマンティクスでも整合。

### ベクトル経路（意味検索）の解決と実測（2026-07-18）

- **A6 ブロッカー解消**: 「UpsertVectors が成功応答を返すのに Search/GetVectors から不可視」の原因は vegapunk 側の未文書化契約 — `VectorEntry.metadata` は固定列マッピングで、認識キーは `node_id` / `text` / `source_type` / `timestamp_ms` の 4 つのみ。**schema スコープは `node_id` 列への `starts_with("{schema}:gen{N}:")` で効くため `metadata.node_id`（= `id` と同一値）が必須**。ingest 側を契約準拠に修正（`vector_entry` ヘルパで `id == metadata.node_id` を構造強制）。
- 受け入れ実測（urtect 再構築後）: `GetVectors({schema:"urtect"})` に 72 vectors（ManualSection 69 + Product 3）が node_id 付きで列挙 / `Search(mode:"local")` が投入 ManualSection id を score 付きで返却。merge 等の後処理は不要（local は即時。global/コミュニティ系のみ merge 待ち）。
- 実機挙動: 意味的言い換え「カメラの映像がぼやけて鮮明ではない」→ allowed 0.75（top=画質の設定。LLM 抽出 + 検索の意味経路が語彙重なりゼロの言い換えを回答に導く）。C 群（NAS/他社カメラ/浴室）は escalate 維持。
- **キャリブレーション留意（要監視）**: backend の vector score はスケール圧縮が強い（完全一致クエリでも ~0.65、無関連でも ~0.53-0.55）。`max(text, vector)` 合成により C 群スコアが 0.53-0.55 まで上昇し、しきい値 0.6 とのマージンが薄い。現状は vector 単独で判定を覆せない安全な構成だが、コーパス拡大・backend モデル変更時は C 群相当の質問で再測定すること。必要になった場合の対策は vector score への上限係数（config 化）を予定。
- ingest 全体 63 秒（69 ページ crawl + 並行 embed 同時 4 + upsert 込み。並行化の実測確認済み）。

### 本番運用時の課題（デモでは保留）

- **担当者登録の本番適用（B6）**。公開前に既存 vegapunk に名簿用 schema と初期担当者を登録し、管理 API の許可・拒否を確認します。
- **デモ商材と signal 語彙のドメイン整合**: 現行サンプルマニュアルは `SVR-HB100`（スマートホームハブ＝電子機器）だが、signal 語彙初版は化粧品・健康食品向け。納品対象の商材を確定し、マニュアルと語彙のドメインを揃える（電子機器なら安全語彙を発熱・発火・感電系に作り直す）。

## S1-12. 追記（2026-10-06、監査ログ poisoned インスタンスの切り離し、Issue #62）

監査ログ（WORM、S1-8）が poisoned になったプロセスのヘルス応答（`/livez` `/healthz` を 503 にする）と自己終了、復旧手順の正本は `docs/superpowers/specs/2026-10-06-poisoned-audit-instance-design.md` とする。本書には状態遷移・振る舞いの表を複製しない。

---

# フェーズロードマップ — Step 2（顧客直チャットボット）/ Step 3（音声対応）への前方互換

本章の Step 2 / Step 3 は**本製品のフェーズ番号**であり、Punk zero ADD の Step 番号とは別物。

**製品は最初から一貫して同一のチャットボット**である。フェーズは利用者と入出力形態の違いでしかない。

```text
Step 1: 担当者利用（同一チャットボットを担当者が使う。訂正＝知識蓄積を最も回しやすいフェーズ）
Step 2: 顧客直（利用者が顧客に変わる。入力一括・出力は gate 後表示）
Step 3: 音声対応（ストリーミング入出力）
```

**フェーズ不変条件（全フェーズで変えない）**:

- **誤答は利用者を問わず NG**。誤答になるかもしれない場合はエスカレーション。これは担当者相手でも顧客相手でも同じ。
- 判定の厳しさ・エスカレーション基準・egress_gate の水準はフェーズ・利用者で変えない。担当者フェーズは「誤答許容度が高い」のではなく、**authoritative な訂正（＝知識蓄積）を同一画面で最も得やすい環境**であるにすぎない。
- 担当者と顧客の差は、敵対的・無関係・曖昧入力の**発生頻度**であって、信頼境界の設計差ではない。担当者も曖昧に聞き、条件を小出しにし、誤った前提で質問する。質問入力を無条件に信頼するフェーズは存在しない（source_authority の権威性は「訂正を永続層に昇格させてよいか」の区別であり、質問入力の信頼とは別物）。

**大原則**: 判定層（3 層判定 / signal 照合 / egress_gate / 学習ループ）と会話層は Step 1 で作ったものを Step 3 まで**無改修で持ち越す**。各フェーズで足すのは入出力の実行系のみ。これを成立させるための Step 1 側の遵守事項を本章末に定める。

## Step 1 → Step 2 の差分

判定層・会話層・出口ゲートの構造差は**ない**。変わるのは次のみ。

- **利用者**: 担当者 → 顧客。EmitContext のチャネル種別が operator → customer_chat になる。
- **訂正の権威性**: 利用者の訂正が authoritative（担当者）→ non_authoritative（顧客。永続層に書けない）に変わる。知識蓄積の入口が細くなるため、蓄積は Step 1 のうちに進める。
- **性能要求**: 顧客直では応答速度が製品品質に直結する（担当者利用でも「人間とチャットしている」速度は必要であり、Step 1 で known_resolution 即答パスは詰めておく）。
- **エスカレーションの表現**: 担当者向けは「エスカレーション先と理由の提示（＋未検証の AI 草案を参考として添付可）」、顧客向けは「確認して折り返します」への変換。中身の判定は同一で、disclosure_scope の出し分けのみ。

**Step 2 移行の判断基準**: 機能の完成ではなく、**昇格済み known_resolution のカバー率**。在庫が薄いまま顧客直に出すと大半が折り返しになり製品として成立しない。

## Step 2: 顧客直（入出力方式）

入力は**確定後の一括受領**、出力は**全文 egress_gate 通過後に表示**。逐次処理系（投機的抽出・endpointing・逐次出力）は Step 2 に持ち込まず、Step 3 に隔離する。

## Step 3: 音声対応

持ち越し（無改修）: 判定層・会話層・学習ループ・egress_gate の関数境界。

Step 3 で新設するもの（逐次処理系＋実行系。既存音声エージェント製品で確立済みの手法）:

- **入力段**: streaming ASR / endpointing（発話終端検出）/ 投機的 signal 抽出（発話途中から抽出を回し、発話確定時に判定だけ確定）/ ASR 誤認識対策 — 低信頼度の危険 signal 候補は (a) signal を立てて安全側に倒す、または (b) 聞き返す。「疑わしきは signal を立てる」原則の入力段への延長であり、判定層は変わらない。
- **出力段**: egress_gate と逐次出力の両立 — known_resolution ヒット（gate 通過が事前確定）は文単位ストリーミングで即時発話。未ヒットの新規生成は**文単位で gate を通してから**発話、または abstain。
- **実行系**: ASR / LLM / TTS の co-location（ネットワーク加算遅延の排除）/ turn-taking 専用モデル（無音長でなく会話手がかりで発話終端・割り込み可否を判定）/ barge-in（発話中も聴取し、割り込みで即停止）/ 低遅延 TTS モデル + 韻律連結（チャンク間に前後テキストを渡す）。
- **目標値**: 人間の話者間ギャップは 100〜300ms、500ms 超で不自然さを知覚される。TTFB 300ms 未満を目標に置く。

## チャネル間の等価性（この分割が成立する根拠）

- **egress_gate と出力ストリーミングの非両立はチャット・音声共通**（チャットの逐次表示でも gate 前に出力が始まる）。Step 2 が一括表示を選ぶのは、この問題を Step 3 に隔離するための設計判断。
- 入力を逐次処理にした時点で、チャットと音声の差は**入力の物理特性（ASR 誤認識の有無）のみ**に縮む。判定層・会話層・出力段の課題は共通。
- **体感速度 = known_resolution カバー率**。ヒットは即答（ストリーミング可）、未ヒットは gate バッファか折り返し。レイテンシ設計と学習ループが同じ変数（昇格カバー率）に効く。

## フルリプレイス回避 — Step 1 実装への遵守事項（追加）

S1-0 の三原則に加え、Step 2 / Step 3 を無改修で載せるために Step 1 実装で守ること:

1. **会話層を Step 1 から持つ**。マルチターンの累積 signal 集合を維持し、毎ターン累積集合で判定層を再判定する（条件が増えたら——変色→変色+カビ——累積集合で再判定し、危険 signal があれば KR を選定せず、無ければ LLM の適用可否判定が追加条件への適用可否を決める。照合原則の変更は不要）。聞き返し（clarification）を第一級の会話行為として持つ。判定の根拠は常に「累積 signal 集合 + known_resolution」であり、会話履歴の言質（「さっき OK と言った」）は判定入力にしない（`/api/reply` 限定の例外は S1-11 節の注記を参照）。判定層は純関数を保ち、この再判定呼び出しに耐える形にする。
2. **egress_gate の入力単位を「全文」に固定しない**。シグネチャは任意のテキスト断片（全文でも文単位でも）を受けられる形にする。Step 1・2 は全文で呼び、Step 3 は文単位で呼ぶ。中身の差し替え（辞書→C′）とは独立に、呼び出し粒度の自由を最初から確保する。
3. **known_resolution の `grade` を Step 1 から運用する**。`auto_answer_audited` への昇格・降格（S1-3）は Step 2 の「顧客直に即答してよいか」の判定にそのまま直結する。Step 1 で昇格制度を回さないと Step 2 に移行できない。
4. **応答の「折り返し変換」を decision の語彙に含める**。Escalate 時の disclosure_scope（既定）に、顧客直チャネル向けの「確認して折り返します」系の応答方針が乗ることを想定し、チャネル種別（operator / customer_chat / customer_voice）を EmitContext に最初から持たせる（Step 1 は operator 固定でよい）。

---

# インターフェース層 — 応答生成 API と LINE アダプタ（Issue #14, デモ v1）

契約（リクエスト/レスポンス JSON、認証方式、応答文の決定規則、会話履歴の扱い、LINE アダプタの挙動、設定・Secret・デプロイ）の正本は `docs/superpowers/specs/2026-08-11-answer-api-line-adapter-design.md` とする。**ここには契約を複製しない**。本節は「何が存在し、責務がどう分かれているか」だけを記す。

## 存在するもの

- `POST /{project_id}/api/reply`（`server/src/api.rs`）: 顧客メッセージを渡すと、そのまま顧客へ送信できる完成済みの応答文を返す HTTP API。`cs-support-mcp` 本体に同居する（config `[api] enabled` で有効化）。
- `line_adapter`（`server/src/bin/line_adapter.rs`）: LINE の webhook を受け、`/api/reply` を呼び、LINE へ返信するだけの独立バイナリ・独立 Cloud Run service（`cs-support-line`）。

## 責務分担（この節が担保すること）

- **判定・応答文生成・egress_gate はすべて `Harness::evaluate()`（本ドキュメントが定義する decision ハーネス）に閉じる。** `/api/reply` はその薄い HTTP アダプタであり、`evaluate()` が返す `decision` と `customer_reply_draft` から応答文を選ぶ純関数（`reply_text_for`）を持つだけで、判定ロジックを持たない。
- **MCP インターフェース（`evaluate_answerability` 等）とは判定経路を共有し、レスポンス整形だけが異なる。** 3 層判定・signal 抽出・escalation 判定・grade 運用は、本ドキュメント本文（S1-1〜S1-11）で定義したものと**同一**で、この節による変更はない。未知 `case_id` の扱いだけ経路ごとに分岐する（`/api/reply` は新規 case へフォールバック、MCP 経路は従来どおり拒否。理由は design doc §2）。
- **LINE アダプタは判断ゼロ。** 署名検証・応答生成 API への 1 コール・LINE への返信・ユーザ単位の会話履歴保持（プロセス内メモリ）のみを行い、判定・生成ロジックを一切持たない。会話履歴は原則、生成プロンプトへの注入にのみ使い、判定（signal 抽出・第1〜3層の escalation 判定・signal 累積）には使わない（既存の case 機構が判定側のターン間文脈を担う）。**例外**: ヒアリング契約 `product_and_symptom` を宣言した第1層ルール（`warranty-failure`）の聞き返し判定（Jev の `has_enough_info`）に限り、顧客発話の履歴が判定入力になる（`[jev] enabled = true` のときのみ動く。適用範囲は「追記: Jev（TypeSafe System One）の適用範囲（Issue #56 / #58、2026-09-21）」節、正本は `docs/superpowers/specs/2026-09-21-jev-shadow-design.md` §7）。
- **名称のタイポ候補の確認は `/api/reply`（CS の経路）がサーバ側で行う（Issue #153）。** 正本は `docs/superpowers/specs/2026-11-23-name-typo-confirmation-design.md`。
  - 顧客の発話や直近の顧客発話の窓に、登録名称（製品の型番・製品名・別名、Punk Records の project schema に登録した社名）から 1 文字だけ違う表記があれば、回答・聞き返し・取扱外の定型応答の前に、顧客の表記と候補を並べて確認する。
  - 確認待ちの候補と確定した名称は case（`support_case.name_confirmation`）に持つ。顧客の返答の解釈は LLM（抽出）、確定・否定・見送りの判断はコードが行う。即時の取次（第1層 mandatory・第2層）は確認より先に判定し、確認で遅らせない。
  - 上記の「会話履歴は判定に使わない」原則の例外として、窓の顧客発話を、確認する表記の取り出しと、確定したターンの検索文（確定した表記を正式表記に置き換えた発話）に使う。履歴の最後の assistant 発話（顧客が受け取った確認文）は、確認への返答を分類する LLM に渡す。
  - LINE アダプタは判断を持たず、MCP 経路と advisor（homesec）経路では確認を行わない。社名は project schema の Company ノードから、取扱製品一覧とは別に読み、取得に失敗しても返信を止めない。
- **相談対象（製品）の切り替えは `/api/reply`（CS の経路）がサーバ側で決定論により検知し、新しい case を作って履歴・累積 signal を引き継がせない（Issue #61）。** LINE アダプタはサーバの指示（応答の `case_reset`）に追従してセッションをリセットするだけで、切り替えの判定自体は行わない（上記「LINE アダプタは判断ゼロ」の原則の範囲内）。advisor（homesec）経路ではこの自動検知を行わない。利用者による明示的なリセット（クイックリプライ「別の相談を始める」、ポストバック）はアダプタ側の挙動としてどちらの経路でも効く。正本は `docs/superpowers/specs/2026-10-06-case-reset-on-topic-switch-design.md`。

## フェーズロードマップとの関係

本節が実装するのは「フェーズロードマップ」章の Step 2（顧客直）が要求する入出力形態の**デモ範囲サブセット**であり、Step 2 そのものではない。「大原則」（判定層・会話層は Step 1 から無改修で持ち越す）はこの実装でも成立している——`/api/reply` は `evaluate()` を経路として追加しただけで、判定層・会話層に変更を加えていない。デモ範囲外（Step 2 移行までに必要）な項目は design doc §9 に列挙されている（会話履歴の AI サマライズ・雑談 triage の高度化・担当者個人単位の identity・権限、等）。
