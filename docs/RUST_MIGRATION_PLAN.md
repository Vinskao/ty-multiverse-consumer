# Consumer 改寫為 Rust：計畫（2026-11-30）

狀態：已建立 Java 回滾分支並開始契約驗證。正式服務仍使用 Java。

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
- **HTTP**：`/people/**`、`/weapons/**`、`/people-images/**`、actuator health（探針）。動工前先確認哪些 HTTP 端點仍有呼叫者，沒人用的不移植。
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

## 開發方法

### 2026-11-30 基準與第一批契約

- Java 基準已備份至遠端 `backup/java-consumer-554916b`。主分支現行 Java 部署路徑仍可作為行為基準。
- 正式 broker 快照有 17 個活躍佇列，含 `damage-calculation` 和 `async-result`。另外四個 weapon 宣告佇列及 `people-delete` 讀取時沒有 consumer，切換前仍須確認拓撲與呼叫者。
- 透過正常正式讀取操作呼叫 Gateway 的 people names 與 weapons，於 OKE 端以 request ID 配對 Java 日誌中的請求與回覆。只取欄位、JSON 型別和固定狀態，替換 request ID、時間和資料值後放入兩個 `production-shape.json`。這兩份能驗證 envelope。各佇列的業務資料及副作用還需要測試環境重放。錄製期間未從正式佇列領取或重送訊息。
- 同法補上 `people-get-all` 的成功回覆，以及 `people-get-by-name`、`weapon-get-by-name` 的找不到資料回覆。後兩個正式請求的 MQ payload 是 JSON 字串欄位，回覆為 `failed`、`data: null`、字串 `error`。測試使用合成錯誤文字，Gateway 當時將這兩個找不到資料的回覆轉成 HTTP 500。
- `mvn -B test` 的 `AsyncResultWireContractTest` 與 `cargo test --manifest-path rust/Cargo.toml --locked` 的 `wire_contract` 共用 fixture。下一批需要涵蓋快取命中的 JSON 字串回覆、資料物件的欄位與日期、失敗回覆，以及寫入交易與發布確認。
- `rust/Dockerfile` 使用已固定 digest 的預建 cargo-chef 映像，依 manifest、lockfile 和目標配置製作依賴層，在外部 Docker 以 `docker build --platform linux/arm64 --target contract-test -f rust/Dockerfile .` 驗證。這是契約測試映像。完整服務映像的冷／暖建置時間須在接入依賴後重新量測。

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

開發方法採用 `rust/tests/delivery.rs` 先定義交付順序，以 `CircuitBreaker::process` 作為處理入口。九個查詢／計算佇列走 `execute_read`，七個寫入佇列走 `execute_or_replay`。永久業務錯誤回傳 `StoredReply::Failed`，並在回覆確認後 ack。資料庫 adapter 必須以同一交易提交寫入、outbox 與結果，重送時依佇列和 request ID 讀回結果。

RabbitMQ adapter 必須讓各訂閱共享同一個斷路器。DB 或 broker 不可用時停止取件，保留手上未 ack 的訊息及原本次數，每 **5 秒**探測一次，兩項都正常才恢復。只對單筆可重試寫入使用 **5、15、45 秒**退避，最多三次。由可信任的重試路徑保存計數，重試發布確認後才 ack 原訊息。耗盡後發布 dead-letter 並告警。dead-letter 發布失敗時保留原訊息，等健康恢復重試移交，避免再次執行業務處理。

讀取錯誤直接嘗試回覆 Failed，確認後 ack。回覆發布也失敗時停放原訊息，恢復後只補送 Failed。adapter 在 broker 重連後也要保留此語意，收到重送的已處理讀取不能再次查詢。無法取得 request ID 的畸形讀取直接 ack 丟棄，避免 broker DLX。

以 `cargo test --manifest-path rust/Cargo.toml --locked --test delivery` 驗證投遞規則、讀取 Failed 回覆及虛擬時間中 20 分鐘 DB 斷線。測試使用替身驗證處理流程。實際停止訂閱、健康探測、重試發布與 settlement 尚待 adapter 整合測試。

### 正式 fixture 覆蓋

- 另以正式唯讀請求和 Consumer 回覆日誌配對，補上 `people-batch-damage`、`weapon-get-by-owner`、`weapon-exists`。目前有八個佇列的正式格式 fixture。
- 七個寫入佇列仍能從 Backend controller 找到發布路徑。現有 Consumer 日誌未提供可以重建的完整請求與回覆。保留這七個佇列的驗收要求。
- `damage-calculation` 的單一訂閱者透過 RabbitMQ channel 和連線 IP 核對為 Java `ty-multiverse-consumer` Pod。未在工作區找到對 `sendDamageCalculationRequest` 的呼叫，且單筆傷害 HTTP 查詢回 200 時，Consumer 日誌未出現對應的 MQ 處理。是否有歷史流量或外部發布者仍待確認。

### 已移植並驗證的讀取佇列

`rust/src/handlers.rs` 的 `PeopleReads`、`WeaponReads` 已涵蓋 `people-get-all`、`people-get-by-name`、`people-get-names`、`people-batch-damage`、`weapon-get-all`、`weapon-get-by-name`、`weapon-get-by-owner`、`weapon-exists`（`damage-calculation` 尚未移植）。以 SQL `jsonb_build_object` 產生與 Jackson 相同的欄位名與 null，時間欄位為 `2026-11-02T07:22:07.603916` 格式。驗證在 `rust/tests/postgres.rs`（隔離 PostgreSQL，`--ignored`）：八個佇列的 fixture 與有資料的案例，另有傷害計算單元測試。

與 Java 一致的語意：

- `people-get-by-name` 以 `LOWER(name) = LOWER($1)` 比對；`weapon-get-by-name` 以主鍵精確比對。找不到時回 Failed，文字沿用 Java 的 `角色不存在: <name>` 與 `武器不存在: <name>`（fixture 內的錯誤文字是合成值，測試只比對其餘欄位）。
- `people-get-all`、`people-get-names`、`weapon-get-all` 沒有 ORDER BY，與 Java 的 `findAll` 相同，順序取決於資料庫。
- `people-batch-damage` 依 Default（人物三項能力加武器 `base_damage`）、BonusAttribute（人物 `attributes` 在武器 `bonus_attributes` 內則加 `bonus_damage`）、StateEffect（人物 `state_attributes` 在武器 `state_attributes` 內則加 `base_damage * 0.05`）依序計算，最後以 Java `Math.round` 語意取整。名稱以 `name IN` 精確比對，重複的找不到名稱會重複列出。

尚未移植：Redis 快取與 `people-get-all` 的五分鐘去重（Rust 版每次直接查詢），以及 Java 讀取失敗時的 `獲取角色列表失敗: ...` 等包裝文字（基礎設施錯誤在 Rust 走重試／斷路器）。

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

先加入 `rust/tests/rabbitmq.rs` 的 Broker 測試，確認缺少 adapter 時編譯失敗，再實作 publisher 和 subscription。使用 Rust 1.88，與 cargo-chef 建置版本一致。RabbitMQ 4.1.8 為查到的正式 broker 版本，隔離測試也使用固定的 4.1.8 版映像。

Adapter 自行宣告 namespaced DLQ 和寫入重試佇列。重試佇列使用 quorum 與至少一次 dead-letter，TTL 期滿經預設交換器回到原業務佇列。發布設定 mandatory，只有收到沒有 return 的 publisher ack 才交回成功。重試計數以 `x-ty-consumer-attempt` 表示。業務佇列及既有交換器綁定由現有拓撲提供。本機 runner `pwsh -File rust/tests/run-rabbitmq.ps1` 使用一次性密碼與僅 loopback 的隨機埠。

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

執行 `pwsh -File rust/tests/run-postgres.ps1` 驗證交易，再用 `pwsh -File rust/tests/run-rabbitmq.ps1 -WithPostgres` 同時啟動兩個隔離容器，驗證既有 outbox 列發到 RabbitMQ 後才標記已發布。runner 使用一次性密碼與 loopback 埠。正式連線依部署 Secret 注入，這個階段只在隔離資料庫測試 schema。

GitHub Actions 的 Rust integration 工作在對應路徑變更時跑相同測試。這條工作使用 GitHub runner 上的隔離容器，和 OKE 的 Jenkins 部署分開。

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
