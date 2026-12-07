# kakeibo backend Rust 移植台帳

Java 21 / Spring Boot 4 の `backend/`（約10,300行）を、**同じ HTTP API・同じ DB スキーマのまま** Rust に書き直すための台帳。
目的はメモリ削減（JVM 約270MB → 目標 30MB 以下）。

- 参照元（変更しない）: `backend/src/main/java/com/study/kakeibo/**`
- 移植先: `backend-rs/`（axum + tokio + sqlx(postgres) + serde + reqwest(rustls)）
- スキーマの正: `backend/src/main/resources/db/migration/V1〜V8`（Rust 側はスキーマを作らない・変えない）
- ポート: 8080

## 1. 共通仕様（Java 版から読み取った挙動）

| 項目 | Java 版 | Rust 版の実装 |
|---|---|---|
| ユーザー識別 | `@RequestHeader("X-User-Id") Long` | `extract::UserId`。欠落/空 → 400「必須ヘッダーが不足しています: X-User-Id」、数値でない → 400「パラメータの型が正しくありません: X-User-Id」 |
| エラー応答 | `ErrorResponseDto`（`status,error,message,path,timestamp,validationErrors`。null は出さない） | `error::AppError` → 同形の JSON。`path` は middleware で埋める |
| IllegalArgumentException | 400 `Bad Request` + 例外メッセージ | `AppError::BadRequest` |
| Bean Validation | 400 `Validation Error` / `入力値に誤りがあります` + `validationErrors{field:msg}` | `AppError::Validation` |
| クエリ必須欠落 | 400「必須パラメーターが不足しています: name」 | `extract::Query` |
| 型変換失敗（パス/クエリ/ヘッダ） | 400「パラメータの型が正しくありません: name」 | 同上 |
| `LocalDate.parse` 失敗（サービス内） | 400「日付の形式が正しくありません。yyyy-MM-dd 形式で指定してください」 | `AppError::DateParse` |
| 未定義パス | 404 `Not Found`「リクエストされたリソースが見つかりません」 | fallback |
| メソッド不一致 | 405「許可されていないHTTPメソッドです: METHOD」 | method_not_allowed_fallback |
| LLM エラー | 502 `LLM Error` | `AppError::Llm` |
| その他すべて（JSON 不正・Content-Type 不正・DB 制約違反など） | 500「予期しないエラーが発生しました」 | `AppError::Internal` |
| JSON 日付 | `LocalDate` → `"2026-12-07"`、`LocalDateTime` → `"2026-12-07T10:15:30.123456"`（秒は常に出す・小数は末尾0除去） | `javafmt::ldt` |
| 金額 | `BigDecimal` を数値のまま（scale 保持。DB から読むと `1500.00`） | `rust_decimal` + serde_json `arbitrary_precision` |
| タイムゾーン | JVM 既定を Asia/Tokyo に固定。`timestamp` 列は JST のローカル時刻 | `time::now()` = UTC+9 の NaiveDateTime |
| CORS | `APP_CORS_ALLOWED_ORIGIN_PATTERNS`（カンマ区切り・`*` ワイルドカード）、credentials=true、methods=GET,POST,PUT,DELETE,PATCH,OPTIONS、headers=* 、不一致は 403 `Invalid CORS request` | `cors.rs` |
| Spring Security 既定ヘッダ | `Cache-Control: no-cache, no-store, max-age=0, must-revalidate` 等 | `cors.rs` で付与 |
| パスワード | BCrypt（`$2a$10$`）。Spring Security 7: `encode(null)=null`、`matches(null/"")=false`、72バイト超の encode は 400 | `bcrypt` クレート |
| API キー暗号化 | `Encryptors.delux(password, salt)` = PBKDF2WithHmacSHA1(1024回, 256bit, salt=hex) + AES-256-GCM(IV 16byte, tag 128bit)、出力 hex(iv‖ct‖tag) | `crypto.rs`（Spring 7.0.0 jar で作った暗号文の復号テストあり） |
| 画像配信 | `/images/**` → `./chat-uploads/` | `routes::images` |
| 定期実行 | `@Scheduled(cron="0 0 * * * *")` 評価バッチ | `main.rs` で毎時0分に実行 |

### 環境変数

| 変数 | 既定 | 用途 |
|---|---|---|
| `SPRING_DATASOURCE_URL` | `jdbc:postgresql://kakeibo-database:5432/kakeibo` | `jdbc:` を外して解釈（`?user=&password=&sslmode=` も可） |
| `SPRING_DATASOURCE_USERNAME` | `postgres` | |
| `SPRING_DATASOURCE_PASSWORD` | `password` | |
| `APP_CORS_ALLOWED_ORIGIN_PATTERNS` | `http://localhost:*,http://127.0.0.1:*,http://192.168.*.*:*,http://10.*.*.*:*,http://172.*.*.*:*` | |
| `APP_ENCRYPTION_PASSWORD` | `dev-change-me-please` | |
| `APP_ENCRYPTION_SALT` | `5c0744940b5c369b` | 16進文字列 |
| `SERVER_PORT` / `PORT` | 8080 | Rust 版のみ（任意） |
| `KAKEIBO_UPLOAD_DIR` | `./chat-uploads/` | Rust 版のみ（任意） |
| `KAKEIBO_PROMPTS_DIR` | なし（バイナリ埋め込み） | Rust 版のみ（任意・上書き用） |
| `RUST_LOG` | `info` | Rust 版のみ |

## 2. エンティティとテーブル

| Java エンティティ | テーブル | 備考 |
|---|---|---|
| User | `"user"` | 予約語なので引用符必須。`created_at` は `@PrePersist` |
| Category | category | `(user_id,name,type)` ユニーク。sort_order, group_name |
| Store | store | `(user_id,name)` ユニーク |
| Entry | entry | amount numeric(38,2)、fund_pool_id/fixed_cost_id は FK なし |
| FixedCost | fixed_cost | |
| FundPool | fund_pool | kind BANK/CASH/CARD、settlement_offset_months(V8) |
| FundTransfer | fund_transfer | auto_card_id=カード自動引き落とし |
| Goal | goal | user_id ユニーク（1ユーザー1件） |
| Inventory | inventory | storage REFRIGERATED/FROZEN/ROOM_TEMP |
| Meal / MealItem | meal / meal_item | items は cascade ALL |
| ShoppingItem | shopping_item | |
| ChatSession / ChatMessage | chat_session / chat_message | |
| UserEvaluation | user_evaluation | frequency OFF/DAILY/WEEKLY/MONTHLY |
| UserLlmConfig | user_llm_config | `(user_id,purpose)` ユニーク、api_key_enc |
| UserMemory | user_memory | |

`@CreationTimestamp` / `@UpdateTimestamp`（Hibernate）は INSERT 時に両方とも現在時刻が入る。Rust 版も INSERT で `created_at` と `updated_at` の両方に同じ時刻を入れる（`user_evaluation` / `user_memory` は `updated_at` のみ、`chat_message` / `fund_transfer` は `created_at` のみ）。

## 3. エンドポイント一覧（全80）

凡例: [x] 移植済み・テストあり / [~] 移植済み（LLM・外部依存のため自動テストは部分的） / [ ] 未移植

### User（`controller/UserController.java`, `service/impl/UserServiceImpl.java`）
- [x] POST `/users/register` — RegisterRequestDto{username,email,password} → UserResponseDto{id,username,email}
- [x] POST `/users/login` — LoginRequestDto{email,password} → UserResponseDto
- [x] GET `/users/me` — → UserResponseDto
- [x] PUT `/users/me/profile` — UpdateProfileRequestDto{username,email} → UserResponseDto
- [x] PUT `/users/me/password` — ChangePasswordRequestDto{currentPassword,newPassword} → 204

### LLM 設定（`controller/LlmConfigController.java`, `service/LlmConfigService.java`）
- [x] GET `/users/me/llm-config` — → LlmConfigsResponseDto{chat,vision}
- [x] PUT `/users/me/llm-config/{purpose}` — LlmConfigRequestDto{baseUrl,model,apiKey,supportsVision,directOcr} → LlmConfigResponseDto
- [x] DELETE `/users/me/llm-config/{purpose}` — → 204

### Category（`controller/CategoryController.java`, `service/impl/CategoryServiceImpl.java`）
- [x] POST `/categories` — CategoryRequestDto{name*,type,groupName} → CategoryResponseDto{categoryId,userId,name,type,groupName,createdAt}
- [x] GET `/categories` — → CategoryResponseDto[]（sort_order, id 順）
- [x] PUT `/categories/{categoryId}` — CategoryRequestDto（名前のみ更新）→ CategoryResponseDto
- [x] PUT `/categories/{categoryId}/group?groupName=` — → CategoryResponseDto
- [x] DELETE `/categories/{categoryId}?reassignTo=` — → 204
- [x] GET `/categories/usage` — → {categoryId: count}
- [x] PUT `/categories/order` — body: Long[] → 204

### Store（`controller/StoreController.java`, `service/impl/StoreServiceImpl.java`）
- [x] POST `/stores` — StoreRequestDto{name*,type} → StoreResponseDto{storeId,userId,name,type,createdAt}
- [x] GET `/stores` — → StoreResponseDto[]
- [x] PUT `/stores/{storeId}` — → StoreResponseDto
- [x] DELETE `/stores/{storeId}` — → 204

### Entry（`controller/EntryController.java`, `service/impl/EntryServiceImpl.java`）
- [x] POST `/entries` — EntryRequestDto{entryDate*,amount*,categoryId*,storeId,type*,memo,note,fundPoolId,excludeFromSimulation} → EntryResponseDto
- [x] GET `/entries?since=&until=` — → EntryResponseDto[]
- [x] PUT `/entries/{entryId}` — → EntryResponseDto
- [x] DELETE `/entries/{entryId}` — → 204
- [x] DELETE `/entries` — 全取引削除 → 204

### Goal（`controller/GoalController.java`, `service/GoalService.java`）
- [x] GET `/goals` — → GoalResponseDto / 未設定は 204
- [x] PUT `/goals` — GoalRequestDto{targetName,targetAmount,targetDate,currentSavings} → GoalResponseDto
- [x] DELETE `/goals` — → 204

### FixedCost（`controller/FixedCostController.java`, `service/FixedCostService.java`, `service/FixedCostPostingService.java`）
- [x] GET `/fixed-costs` — → FixedCostResponseDto[]
- [x] POST `/fixed-costs` — FixedCostRequestDto → 201 FixedCostResponseDto
- [x] PUT `/fixed-costs/{id}` — → FixedCostResponseDto
- [x] POST `/fixed-costs/apply` — → {created:n}
- [x] DELETE `/fixed-costs/{id}` — → 204

### FundPool / 振替（`controller/FundPoolController.java`, `service/FundPoolService.java`, `service/CardSettlementService.java`）
- [x] GET `/pools` — → FundPoolResponseDto[]（主口座が無ければ自動作成・重複の自己修復）
- [x] POST `/pools` — FundPoolRequestDto → 201 FundPoolResponseDto
- [x] PATCH `/pools/{id}` — → FundPoolResponseDto
- [x] POST `/pools/settle` — → {postedFixedCosts, cardSettlements}
- [x] GET `/pools/{id}/entries` — → EntryResponseDto[]（最新の自動引き落とし日より後）
- [x] DELETE `/pools/{id}` — → 204
- [x] GET `/pools/transfers` — → TransferResponseDto[]
- [x] POST `/pools/transfers` — TransferRequestDto{fromPoolId*,toPoolId*,amount*,transferDate*,memo} → 201
- [x] DELETE `/pools/transfers/{id}` — → 204

### Analytics（`controller/AnalyticsController.java`, `service/impl/AnalyticsServiceImpl.java`, `service/benchmark/HouseholdBenchmarkData.java`）
- [x] GET `/analytics/monthly?year&month` — → AnalyticsResponseDto
- [x] GET `/analytics/trend?year&month&months=6` — → TrendResponseDto
- [x] GET `/analytics/analyze?year&month` — → AnalysisResponseDto
- [x] GET `/analytics/benchmark?year&month&ageGroup&household` — → BenchmarkResponseDto

### Simulation（`controller/SimulationController.java`, `service/SimulationService.java`, `service/simulation/MonteCarloSimulationService.java`）
- [x] GET `/simulation?age&insuranceCoverageRate&monthlyIncome&variableExpense&currentSavings&illnessRiskMultiplier&seasonalIntensity&impulseIntensity` — → SimulationResultDto

### Evaluation（`controller/EvaluationController.java`, `service/EvaluationService.java`）
- [x] GET `/evaluation` — → EvaluationResponseDto{frequency,lastRunAt,summary}
- [x] PUT `/evaluation/frequency?frequency=` — → EvaluationResponseDto
- [x] POST `/evaluation/run` — → EvaluationResponseDto
- [x] （スケジューラ）毎時0分 `runDueBatches`

### Admin（`controller/AdminController.java`, `service/AdminService.java`）
- [x] GET `/admin/overview` — → AdminOverviewDto

### Import（`controller/ImportController.java`, `service/impl/ImportServiceImpl.java`）
- [x] POST `/import` — ImportRequestDto{format*,content*} → ImportResultDto
- [x] POST `/import/preview` — → ImportPreviewDto

### Inventory（`controller/InventoryController.java`, `service/impl/InventoryServiceImpl.java`）
- [x] POST `/inventory` — InventoryRequestDto → InventoryResponseDto
- [x] GET `/inventory?storage=` — → InventoryResponseDto[]
- [x] GET `/inventory/expiring?days=3` — → InventoryResponseDto[]
- [x] PUT `/inventory/{id}` — → InventoryResponseDto
- [x] PUT `/inventory/{id}/consume` — → InventoryResponseDto
- [x] DELETE `/inventory/{id}` — → 204

### Meal（`controller/MealController.java`, `service/impl/MealServiceImpl.java`）
- [x] POST `/meals` — MealRequestDto → MealResponseDto
- [x] GET `/meals?since&until` — → MealResponseDto[]
- [x] GET `/meals/{id}` — → MealResponseDto
- [x] DELETE `/meals/{id}` — → 204

### Shopping（`controller/ShoppingController.java`, `service/ShoppingService.java`）
- [x] GET `/shopping` — → ShoppingItemResponseDto[]
- [x] POST `/shopping` — {name*} → 201
- [x] PATCH `/shopping/{id}` — ShoppingItemUpdateDto → ShoppingItemResponseDto
- [x] POST `/shopping/{id}/reestimate` — LLM → ShoppingItemResponseDto
- [x] POST `/shopping/estimate-pending` — LLM 一括 → ShoppingItemResponseDto[]
- [x] DELETE `/shopping/{id}` — → 204

### Receipt（`controller/ReceiptController.java`, `service/ReceiptOcrService.java`, `service/ReceiptCandidateService.java`）
- [~] POST `/receipts/scan`（multipart `file`）— tesseract CLI or Vision LLM → ReceiptDraftDto（Vision 直読みはテスト済み。tesseract 経路は Docker 内でのみ動作確認可能）

### Chat（`controller/ChatController.java`, `service/ChatService.java`, `service/llm/LlmClient.java`）
- [x] GET `/chats/memory` — → {content}
- [x] DELETE `/chats/memory` — → 204
- [x] GET `/chats` — → ChatSessionResponseDto[]
- [x] POST `/chats` — CreateChatRequestDto（任意）→ 201
- [x] GET `/chats/{sessionId}` — → ChatSessionResponseDto
- [x] PATCH `/chats/{sessionId}` — UpdateChatTitleRequestDto{title* ≤100} → ChatSessionResponseDto
- [x] DELETE `/chats/{sessionId}` — → 204
- [x] GET `/chats/{sessionId}/messages` — → ChatMessageResponseDto[]
- [x] POST `/chats/{sessionId}/messages`（multipart content,file）— → SendMessageResponseDto
- [x] POST `/chats/{sessionId}/messages/stream`（multipart）— SSE: user → chunk*/reasoning* → done → title? → related? / error
- [x] PATCH `/chats/{sessionId}/messages/{messageId}` — SendMessageRequestDto{content* ≤4000} → ChatMessageResponseDto
- [x] DELETE `/chats/{sessionId}/messages/{messageId}` — 以降もまとめて削除 → 204

### 静的配信（`config/WebConfig.java`）
- [x] GET `/images/**` — `./chat-uploads/` のファイル

## 4. 移植の順番

1. 骨組み: 設定（jdbc URL 解釈）・DB プール・エラー型・X-User-Id 抽出・CORS・セキュリティヘッダ・404/405
2. 暗号（Encryptors.delux 互換）と BCrypt
3. User → Category → Store → Entry → Goal → FixedCost(+自動記帳) → FundPool(+カード引き落とし)
4. Analytics（monthly/trend/analyze/benchmark）→ Simulation → Evaluation(+スケジューラ) → Admin
5. Import → Inventory → Meal
6. LLM クライアント → LLM 設定 → Shopping → Receipt(OCR) → Chat(+SSE/ツール呼び出し) → images
7. `Dockerfile.rust`（musl 静的リンク + tesseract + node）

## 5. 進捗ログ

- 2026-12-07 骨組み〜手順 4 まで: 共通部品（設定・エラー・CORS・暗号・Java 互換の書式/ハッシュ順）、
  User / Category / Store / Entry / Goal / FixedCost / FundPool / Analytics / Simulation / Evaluation / Admin（55 エンドポイント + 評価スケジューラ）。
  テスト: `cargo test`（ユニット 28・統合 18、テスト DB は postgres:16 + Flyway V1〜V8）。
- 2026-12-07 手順 5: Import（CSV/Markdown）/ Inventory / Meal（12 エンドポイント）。統合テスト 3 本追加。
- 2026-12-07 手順 6: LLM クライアント（通常・ツール呼び出し・ストリーミング・画像）/ LLM 設定 / Shopping / Receipt /
  Chat（SSE・要約・ユーザーメモリ・関連質問・ツール自動判定）/ images（23 エンドポイント）。
  `tests/api_llm.rs` 6 本（テスト内で OpenAI 互換の偽サーバーを起動）。これで全 80 エンドポイント移植。
- 2026-12-08 手順 7: `Dockerfile.rust` + `docker/supervisord.rust.conf`。musl 静的バイナリ 10MB（strip 後）。
  メモリ計測（Linux コンテナ・debian:bookworm-slim 上でバイナリ単体、テスト DB 接続）:
  起動直後 RSS 5.5MB / 取引 200 件登録 + 集計 API 210 回 + シミュレーション（20 並列含む）後のピーク 8.7MB（VmHWM）、スレッド 4。
  Java 版は約 270MB。

## 6. 要確認（Java 版と同じ挙動を優先して移植したもの・判断が必要なもの）

1. **カード引き落とし「翌々月」(settlementOffsetMonths=1)**: Java 版 `settlementDateFor` は「締め月 + offset ヶ月の支払日。
   それが締め日以前なら 1 ヶ月後ろ」という実装のため、締め日 > 支払日の組み合わせでは offset=0 と 1 の結果が同じになる
   （例: 1/31 締め・10日払い → offset 0 でも 1 でも 2/10。「翌々月」なら 3/10 のはず）。
   **→ 2026-12-08 Rust 版で修正済み（ユーザー判断）。** 翌々月 = 翌月の引き落とし日の 1 ヶ月後。
   「翌月」(offset=0) は Java と同じ（2 年分の全締め日 × 支払日で総当たり比較するテストあり）。
   本番のカード 4 枚はすべて offset=0 なので、既存の自動振替の日付は変わらない。
2. **spring-boot-starter-data-rest の自動公開エンドポイント**（`/users`, `/entries` などのリポジトリ REST、
   `/profile`、HAL）は移植しない。`GET /users` でパスワードハッシュ一覧が取れる状態だったため、むしろ塞がるのが正しいはず。
   フロントは使っていない（`frontend/lib/api.ts` で確認）。
3. **Bean Validation の既定メッセージ**: `@NotNull` 等で message 未指定のものは Java の英語既定文
   （`must not be null` など）をそのまま返す。
4. **作成・更新レスポンスの金額 scale**: Java 版は保存直後のエンティティを返すため、リクエストの BigDecimal がそのまま出る
   （`"amount":1500`）。一覧（DB 読み）は `1500.00`。この差も再現している。
5. **ORDER BY の無い一覧**（`/entries`、カテゴリ使用状況など）は Hibernate と同じく ORDER BY 無しの単表 SELECT にしており、
   PostgreSQL のヒープ順になる。結合 SELECT の順序まで厳密に一致する保証は無い（フロントは自前で並べ替えている）。
6. **同額の並び順**: Java の HashMap 反復順（`String.hashCode`/`Long.hashCode`、容量 16 から倍々）を再現して
   安定ソートしている。ツリー化（1 バケット 8 件超）の場合のみ順序が異なりうる。
7. **double の JSON 表記**: Jackson（`Double.toString`）と同じく `1.0E7` 形式を再現（`javafmt::java_double_string`）。
8. **暗号の互換テスト**: フィクスチャは spring-security-crypto 7.0.0 の `Encryptors.delux` で生成した実データ。
   BCrypt も同 7.0.0 で生成したハッシュでログインできることをテスト済み。
9. **`StringSubstitutor`**: プロンプトの `${var}` 置換は 1 パス（値の中の `${...}` は再帰展開しない）。
   Java 版の既定は再帰展開だが、テンプレートに渡す値（ユーザー入力含む）が展開されるのはむしろ危険なため。
10. **シミュレーションの季節係数合計**: Java は `Map.of` の反復順（JVM 起動ごとにランダム）で合計するため最下位ビットが揺れる。
    Rust は固定順。乱数もそもそも非決定的なので実害なし。
11. **`Enum.valueOf` の失敗**（在庫の storage、食事の mealType）は Java と同じく 400
    `No enum constant com.study.kakeibo.entity.StorageType.X`（Java のパッケージ名がそのまま出る）。
    一方 JSON の enum フィールド（取引の type 等）の不正値は Jackson の変換エラーで 500。どちらも Java どおり。
12. **指数表記の金額**（取り込みの `1e3` など）: Java の BigDecimal は `1E+3` と出力するが、Rust は `1000` と出力する。
13. **食事の `servings`**: 省略時は 1、明示的な `null` は「人数は必須です」。Java（DTO の初期値 1）と同じ。
14. **チャット送信（非ストリーミング）は LLM 呼び出し中も DB トランザクションを保持**する（Java の `@Transactional` と同じ）。
    LLM が失敗するとユーザーメッセージも残らない。接続プール 5 本なので、同時に長い応答が重なると枯渇しうる。
15. **`PATCH /chats/memory`** は Spring では `/{sessionId}` にマッチして型変換エラー（400 `パラメータの型が正しくありません: sessionId`）。これも再現。
16. **画像の保存先**: Java は作業ディレクトリ相対の `./chat-uploads/` 固定。Rust も既定は同じだが `KAKEIBO_UPLOAD_DIR` で変更可能にした（追加の環境変数）。
    本番のボリュームのマウント先を Rust 版コンテナでも同じ作業ディレクトリ相対にすること。
17. **SSE のタイムアウト（180 秒）**: Java は SseEmitter のタイムアウトで接続が閉じる。Rust は 180 秒で処理を打ち切りストリームを閉じる
    （error イベントは送らない）。途中まで生成された AI メッセージは保存されない点は同じ。
18. **レシートの tesseract 経路**は開発機に tesseract が無いため自動テスト未実施（コマンド・引数・30 秒タイムアウト・NFKC は Java と同一）。
    `Dockerfile.rust` のイメージ内で実画像を使った確認が必要。

## 7. 本番データでの突き合わせ（2026-12-08）

本番 DB をマスキングしたコピー（金額・日付・種別はそのまま、名前・メモ等はハッシュ化、API キーは削除）を2つ用意した。
本番と同じ Java イメージ（`ghcr.io/lxzlocus/kakeibo@sha256:bfb20e90…`）と Rust 版を、それぞれのコピーにつないで比較した。

- **GET 30 件:** レスポンスが完全一致。エラー応答（400/405/500）も一致。
- **書き込みシナリオ 22 件:** 一致。差は作成時刻のミリ秒差だけ。
- **OCR:** tesseract → LLM 補正の経路を、実イメージ＋偽 LLM で端から端まで確認。
- **発見して修正した差:** Hibernate の `@CreationTimestamp` / `@UpdateTimestamp` は `created_at` / `updated_at` を **UTC** で保存していた。
  一方 `@PrePersist` の `LocalDateTime.now()` と業務ロジックの時刻は JST。Rust 版は全部 JST で書いていたので、`time::db_stamp()`（UTC）を追加して自動タイムスタンプの列だけ置き換えた。
- **メモリ（同じ負荷の後の RSS）:** Rust backend 8MB / Java backend 558MB（`-Xmx256m` のみ指定）。
