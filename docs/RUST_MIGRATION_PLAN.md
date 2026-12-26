# Consumer 改寫為 Rust：計畫（2026-11-30）

Java 工程師讀程式請先看 [RUST_FOR_JAVA_ENGINEERS.md](RUST_FOR_JAVA_ENGINEERS.md)。

狀態：**已上線（2026-11-30 23:44 台北）**。Rust consumer 處理 15 個業務佇列（`damage-calculation` 2026-12-01 起不再訂閱）。**Java 已下線（2026-12-01）**：叢集上的 Java Deployment 與 Service 已刪除，程式只留在分支 `java-legacy`。Jenkins 只部署 Rust 映像（2026-12-08 現行 `sha-aeae86e5828a`，Java 仍為 0）。切換與回滾見文末「正式切換紀錄」。下文各階段的「尚未部署／切換前」是當時的設計紀錄，不代表現況。

## 為什麼是 consumer

| 服務 | Java 檔數 | 實際記憶體（2026-11-30） | 風險 |
|---|---|---|---|
| consumer | 63 | 401Mi（limit 1Gi） | 中：行為可用訊息契約驗收 |
| gateway | 26 | 386Mi（limit 512Mi） | 高：公開流量、Keycloak 登入、cookie、授權 |
| backend | 136 | 536Mi（limit 1Gi） | 高：業務模組與 API 最多 |

Consumer 的輸入輸出都是明確契約（17 個 RabbitMQ 佇列、`async-result` 回覆、outbox 事件、少量 HTTP 端點），可以用同一批訊息比對 Java 與 Rust 的結果。兩個節點記憶體 limit 已超賣（202%、100%），Rust 版預期可省下約 350Mi。重啟紀錄中的 244 次是 cert-manager webhook，不是 Java OOM；記憶體收益要以同負載實測為準。

## 範圍（要完整對等）

- **活躍業務佇列（16 個）**：`people-{get-all,get-by-name,get-names,insert,insert-multiple,update,delete-all,batch-damage}`、`damage-calculation`、`weapon-{get-all,get-by-name,get-by-owner,exists,save,delete,delete-all}`。各佇列的 prefetch 依現行 Reactive listener 設定。
- **回覆佇列（1 個）**：Consumer 發布至 `async-result`，正式 subscriber 已透過 RabbitMQ channel 與 Pod IP 核對為 Gateway。
- **回覆**：寫回 `async-result` 的 JSON（`requestId`、`status`、`data`），欄位名、null 處理、日期格式（`2026-11-02T07:22:07.603916`）、`version` 必須與 Java 一致。
- **outbox**：`BusinessEventOutboxRepository` 的交易內寫入與發布（見 `RELEASE_NOTE_business_event_outbox.md`）。
- **HTTP**：只移植 actuator health 三個探針路徑。`/people/**`、`/weapons/**`、`/people-images/**` 查無呼叫者，不移植（見「執行程序」）。
- **共用庫**：`ty-multiverse-common` 的 response/ErrorCode、event、logging 格式需要在 Rust 重寫對應部分。
- **Redis**：查清 consumer 用 Redis 做什麼（快取或去重），照搬語意。

## 架構

```mermaid
flowchart LR
    GW[Gateway] --> B[Backend]
    B -->|publish request| MQ[(RabbitMQ)]
    MQ -->|people、weapon、damage-calculation| C{Consumer}
    C -->|Java 現行| J[Spring WebFlux + R2DBC]
    C -->|Rust 新版| R[tokio + lapin + sqlx]
    J & R -->|同一交易| PG[(Postgres: people, weapon, outbox)]
    J & R -->|reply| AR[async-result queue]
    PG -->|outbox relay| EV[業務事件 stream]
```

建議 crate：`tokio`、`lapin`（AMQP）、`sqlx`（Postgres，編譯期檢查查詢）、`axum`（HTTP 與 health）、`serde`/`serde_json`、`chrono`、`redis`、`tracing`。

## 自動部署

```mermaid
flowchart LR
  P[main push] --> A[GitHub Actions 整合測試]
  P --> I[GitHub Actions ARM64 映像與 GHCR]
  P --> J[Jenkins 等待相同 commit]
  A --> J
  I --> J
  J --> G{Java 0 副本且 Rust 1 副本}
  G -->|是| D[更新映像並等待 OKE rollout]
  G -->|否| S[停止並回報]
```

## 開發方法

### 2026-12-01 自動部署

每次 main push 觸發映像及整合工作。Jenkins 使用既有 folder credential `GITHUB_TOKEN` 讀取 GitHub Actions 狀態，等待相同 commit 的兩個 push 執行成功，再用既有 Kubernetes service account 更新 Rust consumer 的 SHA 映像並等 rollout。較舊的 Jenkins 執行偵測到 main 已前進時跳過。Java 非零或 Rust 非一副本時停止，避免覆蓋回滾及維護狀態。

執行 `PYTHONPATH=scripts python -m unittest discover -s tests -p test_deploy_wait.py` 驗證等待、失敗及成功狀態。正式部署另核對 Jenkins 執行、映像 SHA 和 rollout。

### 2026-11-30 基準與第一批契約

- Java 基準已備份至遠端 `backup/java-consumer-554916b`。主分支現行 Java 部署路徑仍可作為行為基準。
- 正式 broker 快照有 17 個活躍佇列，含 `damage-calculation` 和 `async-result`。另外四個 weapon 宣告佇列及 `people-delete` 讀取時沒有 consumer，切換前仍須確認拓撲與呼叫者。
- 透過正常正式讀取操作呼叫 Gateway 的 people names 與 weapons，於 OKE 端以 request ID 配對 Java 日誌中的請求與回覆。只取欄位、JSON 型別和固定狀態，替換 request ID、時間和資料值後放入兩個 `production-shape.json`。這兩份能驗證 envelope。各佇列的業務資料及副作用還需要測試環境重放。錄製期間未從正式佇列領取或重送訊息。
- 同法補上 `people-get-all` 的成功回覆，以及 `people-get-by-name`、`weapon-get-by-name` 的找不到資料回覆。後兩個正式請求的 MQ payload 是 JSON 字串欄位，回覆為 `failed`、`data: null`、字串 `error`。測試使用合成錯誤文字，Gateway 當時將這兩個找不到資料的回覆轉成 HTTP 500。
- `mvn -B test` 的 `AsyncResultWireContractTest` 與 `cargo test --manifest-path Cargo.toml --locked` 的 `wire_contract` 共用 fixture。下一批需要涵蓋快取命中的 JSON 字串回覆、資料物件的欄位與日期、失敗回覆，以及寫入交易與發布確認。
- `Dockerfile` 使用已固定 digest 的預建 cargo-chef 映像，依 manifest、lockfile 和目標配置製作依賴層，在外部 Docker 以 `docker build --platform linux/arm64 --target contract-test -f Dockerfile .` 驗證。這是契約測試映像。完整服務映像的冷／暖建置時間須在接入依賴後重新量測。

1. **錄契約**：從正式 Java consumer 的日誌與 `async-result` 收集每個佇列的實際請求與回覆，去除個資後存成 fixture（`tests/fixtures/<queue>/*.json`）。這也是 Java 版目前缺的回歸測試。
2. **契約測試先行（TDD）**：每個佇列一組測試：輸入訊息 → 預期 DB 變化、回覆 JSON、outbox 列。Java 與 Rust 跑同一組 fixture。
3. **重點邊界**：ack 時機（DB 交易 commit 後才 ack）、重送冪等（同 `requestId` 重複投遞不能重複寫入或重複發事件）、毒訊息處理（不可無限重送）、consumer 關機時未完成訊息要 requeue。
4. **影子比對**：在測試 vhost／測試資料庫跑 Rust 版，用 fixture 重放，與 Java 輸出逐欄 diff。
5. **切換**：正式環境先停 Java consumer、啟 Rust consumer（同佇列，避免兩邊同時消費寫入）；觀察一天回覆延遲、錯誤率、記憶體。Java 映像與 Deployment 保留可一鍵回滾。
6. **下線 Java**：穩定一週後移除 Java 程式與 Jenkins 步驟。

### Rust 投遞處理

```mermaid
flowchart TD
    A[收到業務佇列訊息] --> B{JSON 與 request ID 有效}
    B -->|否| C[寫入拒絕，讀取 ack 丟棄]
    B -->|是| K{唯讀佇列}
    K -->|是| L[直接查詢]
    K -->|否| D[交易提交或讀取已保存的回覆]
    L --> E[等待 RabbitMQ 確認回覆，讀取失敗時回 Failed]
    D --> E
    E -->|確認成功| F[Ack]
    D -->|單筆可重試失敗| G{已用完三次重試}
    D -->|依賴故障| S[暫停取件，保留未 ack]
    L -->|依賴故障| S
    E -->|發布失敗| S
    S --> P[每 5 秒檢查 DB 與 Broker]
    P -->|均健康| R[恢復消費，已停放讀取只送 Failed]
    G -->|否| H[帶遞增計數延後發布]
    G -->|是| I[發布至 dead-letter 並告警]
    I -->|確認成功| F
    I -->|發布失敗| S
```

開發方法採用 `tests/delivery.rs` 先定義交付順序，以 `CircuitBreaker::process` 作為處理入口。九個查詢／計算佇列走 `execute_read`，七個寫入佇列走 `execute_or_replay`。永久業務錯誤回傳 `StoredReply::Failed`，並在回覆確認後 ack。資料庫 adapter 必須以同一交易提交寫入、outbox 與結果，重送時依佇列和 request ID 讀回結果。

RabbitMQ adapter 必須讓各訂閱共享同一個斷路器。DB 或 broker 不可用時停止取件，保留手上未 ack 的訊息及原本次數，每 **5 秒**探測一次，兩項都正常才恢復。只對單筆可重試寫入使用 **5、15、45 秒**退避，最多三次。由可信任的重試路徑保存計數，重試發布確認後才 ack 原訊息。耗盡後發布 dead-letter 並告警。dead-letter 發布失敗時保留原訊息，等健康恢復重試移交，避免再次執行業務處理。

讀取錯誤直接嘗試回覆 Failed，確認後 ack。回覆發布也失敗時停放原訊息，恢復後只補送 Failed。adapter 在 broker 重連後也要保留此語意，收到重送的已處理讀取不能再次查詢。無法取得 request ID 的畸形讀取直接 ack 丟棄，避免 broker DLX。

以 `cargo test --manifest-path Cargo.toml --locked --test delivery` 驗證投遞規則、讀取 Failed 回覆及虛擬時間中 20 分鐘 DB 斷線。測試使用替身驗證處理流程。實際停止訂閱、健康探測、重試發布與 settlement 尚待 adapter 整合測試。

### 正式 fixture 覆蓋

- 另以正式唯讀請求和 Consumer 回覆日誌配對，補上 `people-batch-damage`、`weapon-get-by-owner`、`weapon-exists`。目前有八個佇列的正式格式 fixture。
- 七個寫入佇列仍能從 Backend controller 找到發布路徑。現有 Consumer 日誌未提供可以重建的完整請求與回覆。這七個佇列改以 Java 程式推導的測試驗收（見「已移植並驗證的寫入佇列」），切換前仍建議在測試環境以 Java 重放比對。
- `damage-calculation` 的單一訂閱者透過 RabbitMQ channel 和連線 IP 核對為 Java `ty-multiverse-consumer` Pod。未在工作區找到對 `sendDamageCalculationRequest` 的呼叫，且單筆傷害 HTTP 查詢回 200 時，Consumer 日誌未出現對應的 MQ 處理。是否有歷史流量或外部發布者仍待確認。

### 已移植並驗證的讀取佇列

`src/handlers.rs` 的 `PeopleReads`、`WeaponReads` 已涵蓋 `people-get-all`、`people-get-by-name`、`people-get-names`、`people-batch-damage`、`weapon-get-all`、`weapon-get-by-name`、`weapon-get-by-owner`、`weapon-exists`（`damage-calculation` 尚未移植）。以 SQL `jsonb_build_object` 產生與 Jackson 相同的欄位名與 null，時間欄位為 `2026-11-02T07:22:07.603916` 格式。驗證在 `tests/postgres.rs`（隔離 PostgreSQL，`--ignored`）：八個佇列的 fixture 與有資料的案例，另有傷害計算單元測試。

與 Java 一致的語意：

- `people-get-by-name` 以 `LOWER(name) = LOWER($1)` 比對；`weapon-get-by-name` 以主鍵精確比對。找不到時回 Failed，文字沿用 Java 的 `角色不存在: <name>` 與 `武器不存在: <name>`（fixture 內的錯誤文字是合成值，測試只比對其餘欄位）。
- `people-get-all`、`people-get-names`、`weapon-get-all` 沒有 ORDER BY，與 Java 的 `findAll` 相同，順序取決於資料庫。
- `people-batch-damage` 依 Default（人物三項能力加武器 `base_damage`）、BonusAttribute（人物 `attributes` 在武器 `bonus_attributes` 內則加 `bonus_damage`）、StateEffect（人物 `state_attributes` 在武器 `state_attributes` 內則加 `base_damage * 0.05`）依序計算，最後以 Java `Math.round` 語意取整。名稱以 `name IN` 精確比對，重複的找不到名稱會重複列出。

尚未移植：Redis 快取與 `people-get-all` 的五分鐘去重（Rust 版每次直接查詢），以及 Java 讀取失敗時的 `獲取角色列表失敗: ...` 等包裝文字（基礎設施錯誤在 Rust 走重試／斷路器）。

### 已移植並驗證的寫入佇列（2026-11-30）

`src/writes.rs` 的 `writes::handle` 涵蓋 `people-insert`、`people-insert-multiple`、`people-update`、`people-delete-all`、`weapon-save`、`weapon-delete`、`weapon-delete-all`。每個請求都在 `Inbox::execute_write` 內執行：去重、業務 SQL、outbox 事件與保存的回覆同屬一個交易。

```mermaid
flowchart TD
    A[寫入請求] --> B{queue + requestId 已有回覆}
    B -->|有| R[回放保存的回覆，不寫資料、不發事件]
    B -->|沒有| S[savepoint 內：轉換 payload、業務 SQL、succeeded 事件]
    S -->|成功| C[提交 savepoint，保存 Completed 回覆]
    S -->|業務失敗：轉換錯誤、樂觀鎖、22xxx／23xxx| F[回滾 savepoint]
    F --> E[外層交易寫入 failed 事件與 Failed 回覆]
    S -->|其他資料庫錯誤| X[整個交易回滾，不保存回覆，交給重試／斷路器]
    C & E --> T[提交]
```

#### Java 基準從哪裡來

- 正式環境沒有設定 `RABBITMQ_LEGACY_ENABLED`，`application.yml` 預設為 false，所以實際處理寫入佇列的是 `ReactivePeopleConsumer`、`ReactiveWeaponConsumer`。回覆資料、錯誤字首、SQL 語意依這兩個 listener 與 `PeopleService`、`WeaponService`。
- **正式 Java 目前不寫任何業務事件。** `withSucceededEvent`／`recordFailedQuietly`／`recordAfter` 只出現在 legacy 的 `PeopleConsumer`、`WeaponConsumer`。Rust 依 legacy listener 的事件格式寫入 outbox，切換後 `tymb-events` 才會開始收到寫入事件，下游要能接受。
- 寫入佇列沒有正式 fixture。測試的預期 JSON 依 Java 程式推導，並在 `tests/postgres/writes.rs` 註明。

#### 已驗證的行為

| 佇列 | SQL 語意 | 成功回覆 | succeeded 事件（aggregate_id／payload） |
|---|---|---|---|
| `people-insert` | 無 `version` → INSERT 非 null 欄位、version 0；有 `version` → 更新所有欄位（含 null）`WHERE name AND version`，version+1，不符回 `Failed to update table [people]; Version does not match for row with Id [name]` | People 實體（`embedding` 回傳 payload 的值） | name／`{"after": 快照}` |
| `people-update` | 依 name 讀出現有列，非 null 欄位覆蓋，`updatedAt` 為現在時間，version+1 的樂觀鎖更新；payload 的 version 不使用 | 合併後實體 | name／`{"changedFields","before","after"}` 或沒有 before 時 `{"after"}` |
| `people-insert-multiple` | 逐筆 `ON CONFLICT (name) DO UPDATE`，不更新 `created_at`、`version`；`createdAt` 預設現在、`updatedAt` 一律現在 | 實體陣列（version 維持 payload 值，可能為 null）；null payload 回 `[]` | null／`{"count","names"}` |
| `people-delete-all` | `count` 後 `DELETE FROM people` | `null` | null／`{}` |
| `weapon-save` | `ON CONFLICT (weapon)` upsert，null 欄位改為 `''`、`0`、`{}`，version 重設 0，不更新 `created_at` | RETURNING 結果，`bonusAttributes`、`stateAttributes`、`embedding` 一律 null | weapon／diff |
| `weapon-delete` | `DELETE ... WHERE weapon = $1`（大小寫精確），不存在也成功 | `true` | weapon／`{"weapon": name}` |
| `weapon-delete-all` | `DELETE FROM weapon` | `"所有武器已刪除"` | null／`{}` |

Failed 回覆文字：people 三個寫入直接用例外訊息，其餘加上 reactive listener 的字首（`保存武器失敗: `、`刪除武器失敗: `、`刪除所有角色失敗: `、`批量刪除武器失敗: `）。failed 事件的 `error.code` 是 Java 例外類名（`OptimisticLockingFailureException`、`DuplicateKeyException`、`IllegalArgumentException`、`RuntimeException` 等），`error.message` 是沒有字首的第一行，最多 500 字。事件信封與 common `BusinessEvent` 相同：`eventId`（`gen_random_uuid()`）、`eventType`、`aggregateType`、`aggregateId`、`requestId`、`occurredAt`（Jackson ISO instant，三位一組小數）、`actorId: null`、`source: ty-multiverse-consumer`、`schemaVersion: 1`、`payload`、`error`。`embedding` 欄位從不讀寫（Java 兩個實體都標 `@Transient`）。

照搬的 Java 問題（測試已鎖定）：`people-update` 的「找不到就新增」分支永遠因樂觀鎖失敗；DB 中 `version` 為 NULL 的人物無法更新；`weapon-save` 回覆缺陣列欄位，diff 因此把陣列記成「變成 null」。

#### failed 事件的設計

Java 在業務交易回滾後另開交易寫 failed 事件，寫入失敗會被吞掉。Rust 讓 handler 回傳 `WriteOutcome::Failed(Failure)`，`Inbox::execute_write` 先回滾業務 savepoint，再在外層交易寫入 failed 事件與 Failed 回覆後一起提交。業務寫入不會留下，同一 requestId 重送只回放回覆，不會產生第二筆事件。failed 事件若寫入失敗，整個交易回滾並重試，不會吞掉錯誤。

#### 與 Java 刻意不同的地方

- 所有寫入與事件都在單一交易：`people-insert-multiple` 在 Java 是並發寫入後另開交易記事件；Rust 依輸入順序寫入，中途失敗整批不留。
- Java 不回覆的情況，Rust 回 Failed：`people-insert`／`people-update` 的 null payload（Java 空 Mono 直接 ack）、`weapon-save` 的 payload 轉換錯誤或 null（在 reactive chain 外拋出，nack），`weapon-delete` 的非字串 payload（ClassCastException，nack）。
- 轉換錯誤與資料庫錯誤的訊息文字由 Rust 自行產生（Jackson 與 Spring 的 `executeMany; SQL [...]` 前綴無法逐字重現），例外類名維持一致。時間字串由 PostgreSQL 解析，接受的格式比 Jackson 寬。
- 非業務的資料庫錯誤不回 Failed，交給重試與斷路器（與讀取佇列相同的規則）。

#### Redis 快取

Java 寫入後清除 `people`／`weapon` 的 Redis 快取。Rust 讀取不使用快取，所以切換後不必清除。**Java 與 Rust 不可同時消費**：Java 讀取會繼續使用快取，若同時運作，Rust 的寫入不會清除 Java 的快取，Java 會回傳舊資料；兩邊的請求去重也不共用。切換時先停 Java、再啟 Rust。

#### 驗證方式

```
cd rust
cargo test --locked
CONSUMER_TEST_POSTGRES_URL=postgres://postgres:test@localhost:55432/postgres cargo test --locked --test postgres -- --ignored --test-threads=1
```

每個佇列至少涵蓋：成功回覆、資料表狀態與 outbox 列；同一 requestId 重送回放原回覆且不再寫入或發事件；業務失敗回 Failed、不寫業務資料、留下 failed 事件。兩個 delete-all 沒有業務失敗，改測資料庫錯誤時不保存回覆、不寫事件。每個測試使用自己的 schema，可重跑也可並行。

#### 待確認

- 正式 `people` 表的欄位預設值：Spring Data 新增時省略 null 欄位，Rust 照做，結果取決於 DB 預設值。
- JVM 時區：Rust 以 UTC 產生 `LocalDateTime.now()` 對應的時間。若正式 Pod 設定了其他時區，`createdAt`／`updatedAt` 會不同。
- 下游是否準備好接收寫入事件（正式 Java 目前不產生）。

### Lapin transport 與本機 Broker

```mermaid
flowchart LR
    A[業務佇列] -->|basic.consume，沿用 prefetch| B[Lapin subscription]
    B -->|basic.cancel| C[停取件，channel 保留未 ack]
    C -->|basic.consume| B
    C -->|關閉 channel| A
    B --> P[Lapin publisher confirms]
    P -->|mandatory| R[既有 async-result 路由]
    P -->|寫入退避| T[每個寫入佇列 5／15／45 秒 TTL]
    T -->|quorum at-least-once DLX| A
    P -->|耗盡| D[ty-consumer-rs.dead-letter]
```

先加入 `tests/rabbitmq.rs` 的 Broker 測試，確認缺少 adapter 時編譯失敗，再實作 publisher 和 subscription。使用 Rust 1.88，與 cargo-chef 建置版本一致。RabbitMQ 4.1.8 為查到的正式 broker 版本，隔離測試也使用固定的 4.1.8 版映像。

Adapter 自行宣告 namespaced DLQ 和寫入重試佇列。重試佇列使用 quorum 與至少一次 dead-letter，TTL 期滿經預設交換器回到原業務佇列。發布設定 mandatory，只有收到沒有 return 的 publisher ack 才交回成功。重試計數以 `x-ty-consumer-attempt` 表示。業務佇列及既有交換器綁定由現有拓撲提供。本機 runner `pwsh -File tests/run-rabbitmq.ps1` 使用一次性密碼與僅 loopback 的隨機埠。

此階段完成 RabbitMQ 操作介面。斷路器驅動全部訂閱、失敗後重連、SIGTERM 30 秒 drain 和 DB 工作仍需接至執行程序，未連至正式 Broker。首次上線宣告新佇列前須核對正式帳號的權限及拓撲，凡需變更正式既有拓撲須先確認。

### SQLx 寫入交易與持久回放

```mermaid
flowchart TD
    A[開始資料庫交易] --> B{取得 queue 與 request ID 唯一鍵}
    B -->|已有提交| C[讀取已保存的回覆]
    B -->|取得| D[在 savepoint 內執行業務更新與既有 outbox insert]
    D -->|成功| E[保存成功回覆並提交]
    E --> O[Outbox relay 鎖定到期事件]
    O -->|確認已路由| P[更新 published_at]
    O -->|發布失敗| Q[更新 attempt_count 與下次時間]
    D -->|永久失敗| F[回滾 savepoint，保存 Failed 回覆並提交]
    D -->|資料庫錯誤| G[回滾整個交易]
```

開發先用隔離 PostgreSQL 測試定義併發重送、資料與 outbox 回滾，以及永久失敗回覆的回放。使用 `0001_consumer_request_inbox.sql` 加入 `(queue, request_id)` 主鍵。PostgreSQL 唯一鍵負責序列化相同請求。持久回覆、業務 handler 與既有 `business_event_outbox` 寫入共用一個交易。保留七天，清除每批最多 1000 筆，略過鎖定列。

Relay 依既有 `occurred_at, id` 順序選擇到期事件並鎖定列。透過 Lapin 發送到 `tymb-event-exchange`，使用 `event.<eventType>` 和既有 event ID，最多等五秒確認。未確認或無路由的事件保留，退避從 2 秒開始倍增、上限 300 秒。寫回資料庫前若程序中止，事件可能重送，下游沿用 event ID 去重。輪詢／清除排程、部署設定及告警接線仍需接到執行程序。

執行 `pwsh -File tests/run-postgres.ps1` 驗證交易，再用 `pwsh -File tests/run-rabbitmq.ps1 -WithPostgres` 同時啟動兩個隔離容器，驗證既有 outbox 列發到 RabbitMQ 後才標記已發布。runner 使用一次性密碼與 loopback 埠。正式連線依部署 Secret 注入，這個階段只在隔離資料庫測試 schema。

GitHub Actions 的 Rust integration 工作在對應路徑變更時跑相同測試。這條工作使用 GitHub runner 上的隔離容器，和 OKE 的 Jenkins 部署分開。

### 執行程序（runtime，2026-11-30）

`src/main.rs` → `runtime::run`。啟動順序：讀環境變數 → 先開 HTTP（liveness 可回應）→ `Inbox::migrate` → 連 RabbitMQ、宣告與 Java 相同的拓撲（`topology.rs`）、開 publisher confirms 與 DLQ／重試佇列 → 16 個佇列各一個 subscription（沿用 `Queue::prefetch`）→ readiness 變 UP。

```mermaid
flowchart TD
    subgraph 程序
      H[axum :8081<br/>/actuator/health、liveness、readiness]
      S[16 個 subscription task] -->|spawn_blocking| P[BlockingProcessor<br/>CircuitBreaker::process]
      P -->|讀取| RD[PeopleReads / WeaponReads]
      P -->|寫入| WR[writes::handle → Inbox]
      P -->|回覆 confirm| AR[tymb-exchange / async.result]
      P -->|耗盡| DLQ[ty-consumer-rs.dead-letter] --> TG[Telegram：queue、requestId、attempt<br/>同 requestId 每小時一次]
      CB[(共用斷路器)] -.開啟.-> S
      HL[health loop：每 5 秒探測 DB SELECT 1 + broker 連線／重連] -.恢復.-> CB
      PR[每小時清 inbox]
      OR[outbox relay<br/>僅 CONSUMER_BUSINESS_EVENTS_ENABLED=true]
    end
    SIG[SIGTERM] --> D[停止取件 → 等進行中的最多 25 秒 → 關 connection，未 ack 的回佇列]
```

設計重點：

- `Processor` 是同步介面。每筆投遞在 `spawn_blocking` 內以 `Handle::block_on` 執行 sqlx／lapin，每次 DB 呼叫有 `CONSUMER_DB_TIMEOUT_SECONDS`（預設 10 秒）上限，逾時視為依賴故障。每筆投遞用一個新的 `CircuitBreaker` 跑規則，若它被打開就同步打開共用斷路器，避免長 I/O 時持有共用鎖。
- 斷路器打開時，所有 subscription 關閉自己的 channel，RabbitMQ 將未 ack 的訊息（含 lapin 預取的）放回佇列，保留原本的重試計數 header。恢復後重新 `basic.consume`。已停放的讀取（回覆發布失敗）與 dead-letter 移交失敗的寫入以 `(queue, requestId)` 記在記憶體，重送時只補送 Failed 或只重新移交 DLQ，不重跑業務。程序重啟後這份記錄會消失，讀取會重查一次、寫入由 inbox 回放。
- 錯誤分類（`runtime::classify`）：sqlx 的 Io／Tls／Pool 逾時／關閉，以及 SQLSTATE 08、53、57、58、XX 類為依賴故障（暫停全部）。其他資料庫錯誤是單筆錯誤，寫入走 5／15／45 秒重試後進 DLQ，讀取回 Failed。
- `damage-calculation` 仍未移植：訂閱但回 Failed（`Read request could not be completed`），不讓呼叫端等到逾時。
- readiness 與 `/actuator/health` 在啟動完成前、斷路器打開時與關機中回 503 `{"status":"DOWN"}`，liveness 一律 200。

#### 環境變數（沿用 Java Deployment 的名稱）

| 變數 | 來源（k8s/deployment.yaml） | 預設 |
|---|---|---|
| `SPRING_DATASOURCE_HOST`／`_PORT`／`_DBNAME`／`_USERNAME`（密碼讀 Secret `postgres`） | Secret `ty-multiverse-consumer-secrets` | port 5432，其餘必填 |
| `SPRING_DATASOURCE_SSLMODE` | ConfigMap `ty-multiverse-consumer-config`（`disable`） | `require`（同 application.yml） |
| `RABBITMQ_HOST`／`RABBITMQ_PORT`／`RABBITMQ_VIRTUAL_HOST` | Deployment 直接值 `rabbitmq-service`／`5672`／`/` | `localhost`／`5672`／`/` |
| `RABBITMQ_USERNAME`／`RABBITMQ_PASSWORD` | Secret `rabbitmq-credentials` 的 `RABBITMQ_DEFAULT_USER`／`_PASS` | 必填（Rust 不沿用 Java 的 admin 預設密碼） |
| `SERVER_PORT` | ConfigMap（`8081`） | 8081 |
| `CONSUMER_BUSINESS_EVENTS_ENABLED` | 新增，不設 | `false` |
| `TELEGRAM_BOT_TOKEN`／`TELEGRAM_CHAT_ID` | 新增（可共用 maya-sawa 的 bot），不設則不告警 | 無 |
| `CONSUMER_DB_TIMEOUT_SECONDS`／`CONSUMER_SHUTDOWN_GRACE_SECONDS` | 選用 | 10／25 |
| `CONSUMER_DATABASE_URL`／`CONSUMER_AMQP_URL` | 本機用，設了就取代上面的拼裝 | 無 |

`SPRING_DATASOURCE_URL`、Redis、Keycloak、`PUBLIC_*`、`JAVA_OPTS` 不再讀取。

#### 拓撲（與 `RabbitMQConfig`、`EventRabbitMQConfig` 相同）

21 個 Java 宣告的佇列（含沒有 listener 的 `people-delete`、`weapon-insert-multiple`、`weapon-update-*`）都是 durable、`x-message-ttl` = 300000（AMQP 有號 32 位元整數，同 Java `Integer`），綁到 durable direct `tymb-exchange`。另宣告空的 `people-response`、`weapon-response`。事件開啟時才宣告 topic `tymb-event-exchange` 與 stream `tymb-events`（`x-max-age` 30D、`x-max-length-bytes` 10737418240 為 64 位元）。Rust 自己的 `ty-consumer-rs.dead-letter`（durable、無參數）和 21 個 `ty-consumer-rs.retry.*` quorum 佇列是新增的，Java 沒有。隔離 broker 已證實參數不一致會被 `PRECONDITION_FAILED` 拒絕（既有的 `tests/rabbitmq.rs` 用 non-durable 宣告 `people-insert`，所以要用乾淨的 broker 跑）。

#### HTTP 端點

只移植三個 actuator 探針路徑。Gateway 的 `/tymg/health/consumer` 轉到 Backend 的 `/tymb/health/consumer`，Backend 沒有這個路由，也沒有任何程式或清單呼叫 consumer Service（`ty-multiverse-consumer:80`）。Gateway `env/local.properties` 的 `CONSUMER_SWAGGER_URL` 沒有程式引用。`/people/**`、`/weapons/**`、`/people-images/**` 不移植。

#### 本機執行

```
cd rust
$env:CONSUMER_DATABASE_URL='postgres://postgres:test@localhost:55432/postgres'
$env:CONSUMER_AMQP_URL='amqp://fixture:fixture@127.0.0.1:55673/consumer-integration'
$env:SERVER_PORT='18081'
cargo run --locked
curl http://localhost:18081/actuator/health/readiness
```

端對端測試（`tests/runtime.rs`，`#[ignore]`）：`pwsh -File tests/run-runtime.ps1` 啟動一次性 RabbitMQ 4.1.8 與 PostgreSQL 16.11，跑四個測試：讀取回覆、寫入只提交一次且重送回放、`docker pause` DB 時停止消費（不 ack、不進 DLQ、readiness 503）並在恢復後完成、關機時進行中的訊息回到佇列。也可以自備容器，設定 `CONSUMER_TEST_AMQP_URL`、`CONSUMER_TEST_POSTGRES_URL`、`CONSUMER_TEST_PG_CONTAINER` 後執行 `cargo test --locked --test runtime -- --ignored --test-threads=1`。

#### 映像

`docker buildx build --platform linux/arm64 --target runtime -f Dockerfile .`：cargo-chef 依賴層 → `cargo build --release --bin ty-multiverse-consumer` → `gcr.io/distroless/cc-debian12:nonroot`（固定 digest，uid 65532，沒有 shell），映像內只有 binary。2026-11-30 本機 buildx（QEMU）建出 linux/arm64 映像 14 MB，在 arm64 模擬下啟動，缺少設定時以 exit 2 結束。（當時尚未接上 Jenkins 和 k8s 清單；現已改由 GitHub Actions 建映像、`k8s/deployment-rs.yaml` 部署）切換前要改 Deployment：image、移除 `JAVA_OPTS`、調低記憶體 request/limit、`readOnlyRootFilesystem: true`。

## 建置成本（先解決）

節點是 1 vCPU ARM，Jenkins `containerCap=1`。Rust release 編譯在此環境可能 15–30 分鐘，會阻塞其他 repo 的部署。動工前先：

- Dockerfile 用 `cargo-chef` 分層，依賴層只在 `Cargo.lock` 變動時重編；
- 或在本機／GitHub Actions 建 ARM64 映像再推送，Jenkins 只負責部署；
- 目標：一般程式修改的 build 在 10 分鐘內。
- Lapin 與 SQLx 首次加入後，外部 emulated ARM64 測試映像冷建置的依賴烘焙加測試超過 14 分鐘。應在 OKE 之外準備並持久保存依賴快取。完整 runtime 映像與其暖建置尚無量測值。

## 驗收

- 17 個佇列 fixture 全部與 Java 輸出一致；重送、毒訊息、關機 requeue 測試通過。
- 正式切換後：`/tymg/people/names`、`POST /tymg/people/get-all`、`/tymg/weapons` 200；無訊息積壓；記憶體實測值記錄於本文件。
- 安全設定比照現行：非 root、無 SA token、drop ALL、`readOnlyRootFilesystem`（Rust 不需要 /tmp 也可開）。

## 待確認

- HTTP：Gateway、Backend、Maya 和 OKE 清單初步搜尋未見指向 Consumer Service 的設定。三個 `/actuator/health` 探針已確認在 Deployment 使用。是否有叢集內部呼叫者仍需流量證據，尤其是 `/people-images/**`。
- Redis 已確認是 people 清單、名稱、單筆和 weapon 清單的快取。人物／武器寫入會清除資源與傷害快取。`people-get-all` 另用五分鐘 `SET NX` 作查詢去重，業務寫入的冪等性需獨立驗證。
- Common 直接引用 `BusinessEvent`、`BusinessEventType`、`RateLimiterConfiguration`、`RetryConfiguration`、範例服務的 `@Retryable` 和 Logback 遮罩設定。Common 也提供 HTTP 例外轉譯，現有 `SharedErrorHandlingTest` 有覆蓋。未找到對 Common response／ErrorCode 的直接主程式引用，切換前要將既有例外回覆納入 HTTP 契約。
- 寫入的現行行為需分開記錄。Reactive people handler 在 JSON 解析之後才進入會 ack／nack 的處理鏈。部分寫入先完成業務操作、清除快取和送回覆才 ack。批次 people 寫入和 outbox 事件有分開提交的情況。驗收要涵蓋解析失敗、提交後回覆失敗、清除快取失敗、重送與關機，確認新版的資料庫與訊息結果。

### 業務事件預設關閉、people-update 照搬（2026-11-30 使用者決定）

- 正式環境跑的是 `ReactivePeopleConsumer`／`ReactiveWeaponConsumer`（`RABBITMQ_LEGACY_ENABLED` 未設），寫入時**不產生任何業務事件**；正式 `business_event_outbox` 從 2026-08 起只有 1 筆測試事件。Rust 因此預設不寫事件：`postgres::set_business_events`，執行程序啟動時只在 `CONSUMER_BUSINESS_EVENTS_ENABLED=true` 才開。事件程式與測試保留（`tests/postgres.rs` 開啟狀態；`tests/events_disabled.rs` 驗證預設關閉時寫入與失敗都不留 outbox 列）。確認 `tymb-events` 的下游能處理後再開。
- `people-update` 的 Java bug（版本檢查使「找不到就新增」永遠走不到，回 `Version does not match`）照搬，切換穩定後另外修，先寫重現測試。正式日誌 7 天內沒有這個錯誤，看起來是期間沒有更新操作，無法用正式資料確認。

## 正式切換紀錄（2026-11-30 23:44 台北）

2026-12-01：GitHub Actions 映像及整合測試成功後，Jenkins #89 更新至 `sha-50330836d1a1`，Rust 1/1、Java 0/0，rollout 成功。首次測試的 #88 因 kubectl 容器無工作區寫入權限而取消，已在後續提交修正。

Rust consumer（`ty-multiverse-consumer-rs`，映像 `ghcr.io/vinskao/ty-multiverse-consumer-rs:sha-c65c57593817`）已取代 Java consumer 處理 16 個業務佇列。

```mermaid
flowchart TD
  A["推送 replicas 0"] --> B["Jenkins 縮 Java 到 0"]
  B --> C["確認無建置在跑"]
  C --> D["Rust 縮放到 1"]
  D --> E["驗證消費者與 API"]
  E -->|異常| F["Rust 到 0 再開 Java"]
```

- **順序**：先把 `k8s/deployment.yaml` 的 Java `replicas` 改 0 並推送（避免 Jenkins 之後把 Java 拉回來），等 Jenkins 部署完 Java 為 0，才把 Rust 縮放到 1。兩者從未同時消費。
- **映像來源**：Jenkins 節點（1 vCPU、37 GB 磁碟，當天出現過 DiskPressure）不編 Rust。`.github/workflows/rust-image.yml` 在 GitHub 免費 ARM64 執行器上先跑 Dockerfile 的 contract-test 階段、再建 runtime 映像、推到 GHCR（公開，無需拉取憑證）。Deployment 以 `kubectl set image` 指到 `sha-<commit>`，`k8s/deployment-rs.yaml` 手動套用，Jenkins 不管它。
- **切換前後（同一批請求，各 3–5 次平均）**：

  | API | Java | Rust |
  |---|---|---|
  | `GET /tymg/weapons` | 0.74 s | 0.31 s |
  | `GET /tymg/people/names` | 1.77 s | 0.24 s |
  | `POST /tymg/people/get-all` | 3.80 s | 0.39 s |

  Java 有 Redis 快取而 Rust 沒有；Java 的數字含 JVM 與反應式堆疊，未拆開比較。Java consumer 記憶體約 401 Mi；Rust 的 limit 為 128 Mi，實際用量尚未量（distroless 沒有 shell，叢集沒有 metrics-server）。
- **驗證**：RabbitMQ 16 個業務佇列各有 1 個 consumer；retry 與 dead-letter 佇列為空；三支 API 回 200；Rust 日誌只有啟動訊息、0 次重啟；新表 `consumer_request_inbox` 已由啟動時的 migration 建立。
- **未驗證**：寫入佇列（`people-insert`、`people-update`、`weapon-save` 等）沒有在正式環境用資料測過（避免寫入測試資料）；它們目前只在拋棄式 Postgres 驗證。切換後第一筆真實寫入要看日誌與資料。`damage-calculation` 仍訂閱但回 Failed（查無發布者）。

### 回滾

Java 已下線（2026-12-01 刪除叢集上的 Deployment 與 Service）。**Rust 出問題時優先修 Rust**：映像由 `sha-<commit>` 標記，`kubectl set image` 指回上一個正常的 commit 即可；GitHub Actions 為每個 main commit 都建了映像。

只有在 Rust 完全無法使用時才考慮回到 Java：從分支 `java-legacy` 重建映像與 Deployment（含 Jenkinsfile、`k8s/deployment.yaml`），先把 Rust 縮到 0，且**兩者不可同時消費**（去重不共用、Java 讀取會回快取舊資料）。這條路要重新建置，不是一鍵回滾。

## 2026-12-01：main 只留 Rust

Java 程式與 Jenkins 流程移到分支 `java-legacy`；`main` 的 Rust crate 從 `rust/` 搬到 repo 根目錄（`Cargo.toml`、`src/`、`tests/`、`Dockerfile`），`k8s/deployment-rs.yaml` 改名 `k8s/deployment.yaml`（replicas 1，與正式一致），`Jenkinsfile` 只留空流程。**回滾 Java**：先把 Rust 縮到 0，從 `java-legacy` 取得 Java 的 `k8s/deployment.yaml`（replicas 改 1）與 Jenkinsfile 重新建置；Docker Hub 上 `papakao/ty-multiverse-consumer` 既有映像也可直接使用。`include_str!` 與 Dockerfile 路徑已隨搬移調整。

## 2026-12-01：Java 下線與待辦清理

使用者確認 Java 下線，並要求把其他已知問題一併處理。結果：

| 項目 | 結果 |
|---|---|
| Java Deployment／Service | 已從叢集刪除（兩者當時 replicas 0、沒有任何呼叫者引用 Service 名稱）。程式留在分支 `java-legacy`。Jenkinsfile 移除對 Java replicas 的檢查，只確認 Rust replicas 為 1。 |
| `people-update` Java bug | **已修**。找不到人時改為新增（version 0）；`version` 為 NULL 的列視為 0，更新後為 1（SQL 用 `IS NOT DISTINCT FROM`）。測試：`tests/postgres/writes.rs::people_update_merges_non_null_fields_and_records_the_diff`。 |
| `damage-calculation` | **已移除訂閱**（`Queue` 由 16 個變 15 個）。`sendDamageCalculationRequest` 在 Backend 沒有任何呼叫者。佇列仍由 `topology.rs` 宣告，維持 broker 既有形狀。 |
| Rust 記憶體 | 以 kubelet cadvisor 量到工作集約 9.3 MiB、歷史最高約 11 MiB（Java 約 401 MiB）。limit 128 Mi 綽綽有餘。 |
| Pod 時區 | 不再有意義：Java 已下線，`createdAt`／`updatedAt` 一律由 Rust 以 UTC 產生。 |
| HTTP 呼叫者（`/people-images/**` 等） | 搜尋 Backend、Gateway、Common、Frontend、Maya 與 OKE 清單，沒有任何引用 `ty-multiverse-consumer` 這個 Service 名稱；Service 已刪除。 |
| Redis 快取與 `people-get-all` 五分鐘去重 | **決定不移植**。Rust 每次直接查 DB，記憶體與延遲都有餘裕；去重由 `consumer_request_inbox` 負責。 |
| Java 的「獲取角色列表失敗: ...」錯誤包裝文字 | **決定不移植**。目前沒有下游解析該文字。 |
| 業務事件 | 維持預設關閉。要開須先確認 `tymb-events` 的下游；工作區內只有 Backend／Common 宣告該 stream，沒有程式消費它。 |
| 正式 `people` 欄位預設值 | **未查**：需要進正式 Postgres 查 `information_schema`，執行權限被擋下，等使用者決定。 |
| `people-delete` 與四個 weapon 佇列沒有 consumer | 這些佇列在 Backend 只有 `sendPeopleDeleteAllRequest` 與 `sendWeaponExistsRequest` 有呼叫者（已涵蓋）；其餘沒有發布者，不需要訂閱。 |
| 寫入佇列正式驗證 | 仍待第一筆真實寫入：看日誌與 `consumer_request_inbox`。不要為了驗證而寫測試資料。 |


2026-12-07：手動以 `kubectl set image` 部署 `sha-715ae13b6cfc`（`firstName`／`lastName` 寫入），rollout 成功、Ready 1/1、啟動訂閱 15 個佇列、dead-letter 為空。Java 已下線。

2026-12-07：`sha-29454be9a1f1`（`codeFirstName`／`codeLastName`／`title` 取代 `nameOriginal`／`codeName`）上線，Ready 1/1。正式寫入已驗證：sheet 同步 174 筆寫入新欄位、時間戳陣列可解析、關係分數未變。

- 2026-12-08：`sha-aeae86e5828a` 上線。people 讀寫移除 `age`、`gaveBirth`，資料庫同日刪除兩欄（刪前 CSV 與完整備份已留）。首次推送漏改測試 fixture 致 integration 失敗（#100），修正後 #101 成功。
