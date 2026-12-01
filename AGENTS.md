# TY Multiverse Consumer - Agent Guide

## 文件規定

除 `AGENTS.md` 與 `README.md` 外，所有 Markdown 文件放在 `/docs`。

## 分支

- `main`：**只有 Rust**，是部署來源。不要把 Java 程式放回 `main`。
- `java-legacy`：切換前的 Java 版本（含 Jenkinsfile、pom.xml），只用於回滾。回滾步驟見 `docs/RUST_MIGRATION_PLAN.md`。

## 專案

Rust consumer（tokio + lapin + sqlx）：消費 16 個 RabbitMQ 業務佇列，寫 PostgreSQL，回覆 `async-result`。技能：`ty-multiverse-consumer-rs`（部署、排查、回滾、正式環境驗證）。

## 常用指令

```bash
cargo +1.88.0 test --locked
pwsh tests/run-postgres.ps1
pwsh tests/run-rabbitmq.ps1 -WithPostgres
pwsh tests/run-runtime.ps1
```

工具鏈固定 1.88.0（`rust-toolchain.toml`）。整合測試用拋棄式容器，不要連正式資料庫。

## 部署

1. 推送到 `main` 後，GitHub Actions 跑契約測試並建映像，推到 GHCR，標籤 `sha-<commit 前 12 碼>`。
2. 在叢集：`kubectl set image deploy/ty-multiverse-consumer-rs ty-multiverse-consumer-rs=ghcr.io/vinskao/ty-multiverse-consumer-rs:sha-<tag>`。
3. `k8s/deployment.yaml` 手動套用，Jenkins 不參與（`Jenkinsfile` 是空的）。

## 規則

- 佇列宣告參數必須與舊版一致（只帶 `x-message-ttl` 整數），否則 broker 回 `PRECONDITION_FAILED`。
- 同一批佇列同時只能有一個 consumer 版本。
- 回覆格式用 `tests/fixtures` 的正式錄製比對，改動時一併更新測試。
- 密碼與連線字串只放 k8s Secret／環境變數，不進 Git。
