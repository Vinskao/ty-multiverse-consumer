# 給 Java 工程師的 Rust consumer 導讀

目標：沒寫過 Rust 的人，也能知道「訊息從哪進來、在哪處理、怎麼回覆、壞了看哪裡」。整體設計與切換紀錄在 [RUST_MIGRATION_PLAN.md](RUST_MIGRATION_PLAN.md)，這份只講怎麼讀程式碼。舊的 Java 版在分支 `java-legacy`，可以並排對照。

## 一張圖看懂

```mermaid
flowchart TD
  M["main.rs 讀設定、建執行緒池"] --> R["runtime::run 啟動全部工作"]
  R --> C["consume × 15 每個佇列一個訂閱"]
  R --> H["health_loop 每 5 秒探測 DB 與 broker"]
  R --> P["prune_loop 清舊去重紀錄"]
  R --> O["relay_loop 事件 outbox 轉發"]
  R --> W["axum 健康檢查 /actuator/health"]
  C --> D["handle_delivery 收到一則訊息"]
  D --> B["CircuitBreaker.process 決策"]
  B -->|讀取佇列| X["handlers.rs 直接查 DB"]
  B -->|寫入佇列| Y["writes.rs 同一交易寫入並記去重"]
  X --> Z["發到 async-result 等 broker 確認"]
  Y --> Z
  Z --> A["ack 原訊息"]
```

白話：Java 版是 Spring 幫你接線（`@RabbitListener`、`@Transactional`、`@Retryable`）。Rust 沒有框架幫你藏東西，**所有接線都明寫在 `runtime.rs`**，所以那支檔案最長，也最值得先讀。

## Java 對照表

| Java / Spring | Rust 這裡的對應 | 在哪 |
|---|---|---|
| `application.yml` + `@Value` | `Config::from_env()` 讀環境變數，缺值就 exit 2 | `src/config.rs` |
| `@SpringBootApplication` main | `fn main()` 建 tokio 執行緒池（2 條）並跑 `runtime::run` | `src/main.rs` |
| `@RabbitListener` | `consume()` 每個佇列一個 async 迴圈 | `src/runtime.rs` |
| `RabbitMQConfig` 宣告佇列 | `topology::declare`，參數與 Spring 逐一相同（否則 broker 回 PRECONDITION_FAILED） | `src/topology.rs` |
| 佇列名稱常數／enum | `enum Queue`（15 個值，`name()` 給字串） | `src/delivery.rs` |
| DTO / `@JsonProperty` | `struct AsyncRequest` + `#[derive(Deserialize)]`，`rename_all = "camelCase"` | `src/lib.rs` |
| `Optional<T>` | `Option<T>`（`Some`／`None`） | 到處 |
| 例外 `try/catch` | `Result<T, E>` 加 `?` 往上傳；沒有 unchecked exception | 到處 |
| `@Transactional` | 明寫的 sqlx 交易：寫業務表、去重表、outbox 同一個 `commit` | `src/writes.rs`、`src/postgres.rs` |
| Spring Data / JPA entity | **沒有 ORM**：手寫 SQL，用 `jsonb_build_object` 直接組成與 Java 相同的 JSON | `src/handlers.rs` |
| Resilience4j 斷路器 | 自寫 `CircuitBreaker`（開啟後暫停取件，每 5 秒探測） | `src/delivery.rs` |
| `@Retryable` | 暫時性錯誤依 5、15、45 秒各重試一次，用完進 dead-letter | `src/delivery.rs`、`src/rabbitmq.rs` |
| Logback + Telegram appender | `println` 風格的 `log()` + `Alerter`（1 小時去重） | `src/runtime.rs`、`src/telegram.rs` |
| Actuator health | axum 的 `/actuator/health`（readiness 503／liveness 200） | `src/runtime.rs` |
| `pom.xml` | `Cargo.toml`（依賴）、`Cargo.lock`（鎖版本，要 commit） | 根目錄 |
| Flyway | `migrations/*.sql`（只有去重表） | `migrations/` |
| JUnit + Testcontainers | `tests/*.rs`，用 `tests/run-*.ps1` 起拋棄式容器 | `tests/` |

## 建議閱讀順序（約 1 小時）

1. `src/lib.rs`（58 行）：請求與回覆的 JSON 長相。
2. `src/delivery.rs`：`Queue` enum、`Disposition`（這則訊息最後怎麼了）、`CircuitBreaker::process`。**業務決策全在這裡，而且完全不碰網路**，所以能用單元測試跑。
3. `src/handlers.rs`：讀取佇列怎麼查 DB 並組 JSON。
4. `src/writes.rs`：寫入佇列。先看 `handle`，再看 `people_insert`、`weapon_save`。
5. `src/runtime.rs`：先看 `run_with_listener`（啟動了哪些工作）→ `consume` → `handle_delivery`。
6. `src/rabbitmq.rs`、`src/topology.rs`、`src/postgres.rs`：與 broker／DB 的細節，出問題再看。

## 幾個一定會卡住的 Rust 觀念

- **`async` / `await`**：像 Reactor 的 `Mono`，但寫起來是一般順序程式。`.await` 才會真的執行。tokio 就是執行緒池與排程器（對應 Netty／Reactor scheduler）。
- **`Result` 與 `?`**：函式回 `Result<成功, 錯誤>`，`foo()?` 等於「失敗就立刻 return 這個錯誤」。讀到 `?` 就當成「這裡可能丟例外並向上傳」。
- **`match`**：加強版 switch，必須列出所有情況，編譯器會檢查漏掉的。`Queue` 新增一個值，所有 `match` 沒處理就編不過，這是刻意的安全網。
- **所有權與 `&`**：變數只有一個擁有者；`&x` 是借用（像傳參考、唯讀）、`&mut x` 是可改的借用。`.clone()` 是明確複製。看到 `Arc<Shared>` 就是「多執行緒共享、引用計數」，約等於 Java 的共享物件，`Mutex` 就是 `synchronized`。
- **`'a`、`<'_>` 這種標記**：生命週期，告訴編譯器「這個借用活多久」。讀程式時可以先忽略。
- **沒有 `null`**：用 `Option`；沒有繼承：用 `trait`（≈ interface，如 `Processor`）與 `enum`（可帶資料，≈ sealed class）。
- **`#[derive(...)]`**：註解式自動產生程式碼，像 Lombok。

## 為什麼這樣切（為了好測，而不是為了炫技）

`CircuitBreaker::process` 只依賴 `trait Processor`（四個動作：讀、寫並去重、發布確認、dead-letter 確認）。測試用假的 `Processor` 就能驗證「成功 ack、重複回放、失敗重試、斷路器打開」等所有分支，不需要 broker。真正連 RabbitMQ 與 PostgreSQL 的是 `runtime.rs` 的 `BlockingProcessor`，由整合測試覆蓋。

## 日常操作

```bash
cargo +1.88.0 test --locked                 # 單元與契約測試（不用 Docker）
pwsh tests/run-postgres.ps1                 # 拋棄式 PostgreSQL
pwsh tests/run-rabbitmq.ps1 -WithPostgres   # 真 RabbitMQ
cargo +1.88.0 fmt && cargo +1.88.0 clippy   # 格式與靜態檢查（像 checkstyle）
```

- 改程式後推送 `main`，GitHub Actions 建 ARM64 映像到 GHCR，再用 `kubectl set image` 部署（細節見技能 `ty-multiverse-consumer-rs`）。**不要在 OKE 節點編譯**，1 vCPU 會被拖垮。
- 看懂一則訊息怎麼走：在 `handle_delivery` 找它被送進哪個 `Disposition`，對照 `delivery.rs` 的 `Disposition` 註解。
- 日誌找 `retrying`、`rejecting`、`dead-letter`、`circuit` 這幾個關鍵字。

## 新增一個佇列要改哪裡

1. `delivery.rs`：`Queue` enum、`ALL`、`name()`、`is_read_only()`、`prefetch()`（編譯器會逼你補齊每個 `match`）。
2. `topology.rs`：確認佇列與 routing key 已宣告（參數必須與 broker 現況一致）。
3. 讀取補 `handlers.rs`，寫入補 `writes.rs`；寫入一律同交易記去重與 outbox。
4. `tests/fixtures/<queue>/production-shape.json` 與對應測試（先寫失敗測試）。
5. 同一個 commit 更新 Mermaid 圖與 `RUST_MIGRATION_PLAN.md`。
