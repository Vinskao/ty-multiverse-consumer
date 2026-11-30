# Consumer 改寫為 Rust：計畫（2026-11-30）

狀態：計畫已核可，尚未動工。Java 版仍是正式版本。

## 為什麼是 consumer

| 服務 | Java 檔數 | 實際記憶體（2026-11-30） | 風險 |
|---|---|---|---|
| consumer | 63 | 401Mi（limit 1Gi） | 中：行為可用訊息契約驗收 |
| gateway | 26 | 386Mi（limit 512Mi） | 高：公開流量、Keycloak 登入、cookie、授權 |
| backend | 136 | 536Mi（limit 1Gi） | 高：業務模組與 API 最多 |

Consumer 的輸入輸出都是明確契約（17 個 RabbitMQ 佇列、`async-result` 回覆、outbox 事件、少量 HTTP 端點），可以用同一批訊息比對 Java 與 Rust 的結果。兩個節點記憶體 limit 已超賣（202%、100%），Rust 版預期可省下約 350Mi。重啟紀錄中的 244 次是 cert-manager webhook，不是 Java OOM；記憶體收益要以同負載實測為準。

## 範圍（要完整對等）

- **佇列（17 個，concurrency 2）**：`people-{get-all,get-by-name,get-names,insert,insert-multiple,update,delete-all,batch-damage}`、`weapon-{get-all,get-by-name,get-by-owner,exists,save,delete,delete-all}`、`async-result`。
- **回覆**：寫回 `async-result` 的 JSON（`requestId`、`status`、`data`），欄位名、null 處理、日期格式（`2026-11-02T07:22:07.603916`）、`version` 必須與 Java 一致。
- **outbox**：`BusinessEventOutboxRepository` 的交易內寫入與發布（見 `RELEASE_NOTE_business_event_outbox.md`）。
- **HTTP**：`/people/**`、`/weapons/**`、`/people-images/**`、actuator health（探針）。動工前先確認哪些 HTTP 端點仍有呼叫者，沒人用的不移植。
- **共用庫**：`ty-multiverse-common` 的 response/ErrorCode、event、logging 格式需要在 Rust 重寫對應部分。
- **Redis**：查清 consumer 用 Redis 做什麼（快取或去重），照搬語意。

## 架構

```mermaid
flowchart LR
    GW[Gateway] -->|publish request| MQ[(RabbitMQ)]
    MQ -->|people-*/weapon-* queues| C{Consumer}
    C -->|Java 現行| J[Spring WebFlux + R2DBC]
    C -->|Rust 新版| R[tokio + lapin + sqlx]
    J & R -->|同一交易| PG[(Postgres: people, weapon, outbox)]
    J & R -->|reply| AR[async-result queue]
    PG -->|outbox relay| EV[業務事件 stream]
```

建議 crate：`tokio`、`lapin`（AMQP）、`sqlx`（Postgres，編譯期檢查查詢）、`axum`（HTTP 與 health）、`serde`/`serde_json`、`chrono`、`redis`、`tracing`。

## 開發方法

1. **錄契約**：從正式 Java consumer 的日誌與 `async-result` 收集每個佇列的實際請求與回覆，去除個資後存成 fixture（`tests/fixtures/<queue>/*.json`）。這也是 Java 版目前缺的回歸測試。
2. **契約測試先行（TDD）**：每個佇列一組測試：輸入訊息 → 預期 DB 變化、回覆 JSON、outbox 列。Java 與 Rust 跑同一組 fixture。
3. **重點邊界**：ack 時機（DB 交易 commit 後才 ack）、重送冪等（同 `requestId` 重複投遞不能重複寫入或重複發事件）、毒訊息處理（不可無限重送）、consumer 關機時未完成訊息要 requeue。
4. **影子比對**：在測試 vhost／測試資料庫跑 Rust 版，用 fixture 重放，與 Java 輸出逐欄 diff。
5. **切換**：正式環境先停 Java consumer、啟 Rust consumer（同佇列，避免兩邊同時消費寫入）；觀察一天回覆延遲、錯誤率、記憶體。Java 映像與 Deployment 保留可一鍵回滾。
6. **下線 Java**：穩定一週後移除 Java 程式與 Jenkins 步驟。

## 建置成本（先解決）

節點是 1 vCPU ARM，Jenkins `containerCap=1`。Rust release 編譯在此環境可能 15–30 分鐘，會阻塞其他 repo 的部署。動工前先：

- Dockerfile 用 `cargo-chef` 分層，依賴層只在 `Cargo.lock` 變動時重編；
- 或在本機／GitHub Actions 建 ARM64 映像再推送，Jenkins 只負責部署；
- 目標：一般程式修改的 build 在 10 分鐘內。

## 驗收

- 17 個佇列 fixture 全部與 Java 輸出一致；重送、毒訊息、關機 requeue 測試通過。
- 正式切換後：`/tymg/people/names`、`POST /tymg/people/get-all`、`/tymg/weapons` 200；無訊息積壓；記憶體實測值記錄於本文件。
- 安全設定比照現行：非 root、無 SA token、drop ALL、`readOnlyRootFilesystem`（Rust 不需要 /tmp 也可開）。

## 待確認

- consumer HTTP 端點的呼叫者（gateway 路由或其他服務）。
- Redis 用途。
- `ty-multiverse-common` 中 consumer 實際用到的類別清單。
