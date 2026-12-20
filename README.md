# TY Multiverse Consumer

![Rust](https://img.shields.io/badge/Rust-1.88-DEA584.svg) ![RabbitMQ](https://img.shields.io/badge/RabbitMQ-lapin-FF6600.svg) ![PostgreSQL](https://img.shields.io/badge/PostgreSQL-SQLx-336791.svg)

RabbitMQ 業務請求的 consumer：從 15 個佇列讀請求、寫 PostgreSQL，再把結果回覆到 `async-result`。2026-11-30 起由 Rust 版取代 Java 版處理正式流量。

**`main` 只放 Rust，也是部署來源。** 舊的 Java（Spring WebFlux）版本保留在分支 [`java-legacy`](https://github.com/Vinskao/ty-multiverse-consumer/tree/java-legacy)，只在回滾時使用。

## 架構

### 整體架構

```mermaid
flowchart LR
    BE["ty-multiverse-backend（發布請求）"] -->|"AMQP publish"| EX["tymb-exchange（direct）"]
    EX --> Q["15 個業務佇列 people-* / weapon-*"]

    subgraph CONSUMER["ty-multiverse-consumer（Rust，src/）"]
        MAIN["main.rs + config.rs（環境變數）"] --> RT["runtime.rs 執行程序"]
        RT --> SUB["rabbitmq.rs Subscription"]
        SUB --> DEL["delivery.rs 路由與重試規則"]
        DEL --> HR["handlers.rs 讀取佇列"]
        DEL --> WR["writes.rs 寫入佇列"]
        HR --> INBOX["postgres.rs Inbox（去重＋交易）"]
        WR --> INBOX
        RT --> PUB["rabbitmq.rs Publisher（confirm）"]
        RT --> BG["背景工作：health / prune / outbox relay"]
        RT --> HTTP["axum /actuator/health"]
        RT --> TG["telegram.rs 告警"]
    end

    Q --> SUB
    INBOX --> PG[("PostgreSQL：people、weapon、consumer_request_inbox、business_event_outbox")]
    BG --> PG
    PUB --> AR["async-result 佇列（回覆）"]
    PUB --> RQ["ty-consumer-rs.retry.*（5／15／45 秒）"]
    PUB --> DLQ["ty-consumer-rs.dead-letter"]
    RQ -->|"TTL 到期回原佇列"| Q
    BG -->|"CONSUMER_BUSINESS_EVENTS_ENABLED"| EVX["tymb-event-exchange → tymb-events stream"]
    TG -->|"HTTPS sendMessage"| TGAPI["Telegram Bot API"]
    K8S["Kubernetes probes"] --> HTTP
```

### 單筆投遞流程（`src/runtime.rs`、`src/postgres.rs`）

```mermaid
flowchart TD
    A["RabbitMQ 業務佇列"] --> B{"查去重表"}
    B -->|已處理| E["回放原回覆"]
    B -->|新請求| C["同一交易寫入"]
    C --> D["提交交易"]
    D --> E
    E --> F["broker 確認後 ack"]
    C -->|暫時性錯誤| R["發布到 retry 佇列（5、15、45 秒）"]
    R -->|重試用完| DL["dead-letter 佇列"]
```

| 項目 | 做法 |
|---|---|
| 技術 | tokio、lapin（RabbitMQ）、sqlx（PostgreSQL）、axum（健康檢查） |
| 去重 | `consumer_request_inbox`（佇列＋requestId），寫入與去重記錄同一交易 |
| 故障 | 依賴故障由斷路器暫停取件；單筆暫時性錯誤依 5、15、45 秒重試，用完進 dead-letter |
| 業務事件 | `business_event_outbox`，預設關閉（`CONSUMER_BUSINESS_EVENTS_ENABLED`） |

**不熟 Rust？先讀 [docs/RUST_FOR_JAVA_ENGINEERS.md](docs/RUST_FOR_JAVA_ENGINEERS.md)**（Java 對照表、閱讀順序、新增佇列步驟）。

詳細設計、切換與回滾紀錄：[docs/RUST_MIGRATION_PLAN.md](docs/RUST_MIGRATION_PLAN.md)。

## 建置與測試

```bash
cargo +1.88.0 test --locked                 # 單元與契約測試
pwsh tests/run-postgres.ps1                 # 拋棄式 PostgreSQL 整合測試
pwsh tests/run-rabbitmq.ps1 -WithPostgres   # 真 RabbitMQ 整合測試
```

映像由 GitHub Actions（`.github/workflows/rust-image.yml`，ARM64 執行器）建置並推到 GHCR `ghcr.io/vinskao/ty-multiverse-consumer-rs`。不要在 OKE 節點上編譯 Rust。
