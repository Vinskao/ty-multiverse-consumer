# TY Multiverse Consumer - Agent Guide

## 文件規定

除 `AGENTS.md` 與 `README.md` 外，所有 Markdown 文件放在 `/docs`。

## 分支

- `main`：**只有 Rust**，是部署來源。不要把 Java 程式放回 `main`。
- `java-legacy`：Java 版本（含 Jenkinsfile、pom.xml）的歷史保存。Java 已於 2026-12-01 下線，叢集上的 Deployment 與 Service 已刪除；不要把它部署回來，Rust 出問題優先 `kubectl set image` 到上一個正常的 `sha-<commit>`。

## 專案

Rust consumer（tokio + lapin + sqlx）：消費 16 個 RabbitMQ 業務佇列，寫 PostgreSQL，回覆 `async-result`。技能：`ty-multiverse-consumer-rs`（部署、排查、回滾、正式環境驗證）。

## 常用指令

```bash
cargo +1.88.0 test --locked
bash scripts/test_smoke_queues.sh      # 部署後冒煙檢查（15 個佇列都有 consumer）的測試
bash scripts/test_rollback_previous.sh  # 冒煙失敗自動回滾的測試
pwsh tests/run-postgres.ps1
pwsh tests/run-rabbitmq.ps1 -WithPostgres
pwsh tests/run-runtime.ps1
```

工具鏈固定 1.88.0（`rust-toolchain.toml`）。整合測試用拋棄式容器，不要連正式資料庫。

## 部署

1. 推送到 `main` 後，GitHub Actions 跑契約測試並建映像，推到 GHCR，標籤 `sha-<commit 前 12 碼>`。
2. Jenkins 等待相同 commit 的 GitHub Actions 映像與整合測試成功，檢查 consumer 副本狀態後更新叢集映像並等待 rollout。
3. `k8s/deployment.yaml` 仍以人工管理。查驗 Jenkins 部署紀錄及實際映像 SHA。

## 規則

- 佇列宣告參數必須與舊版一致（只帶 `x-message-ttl` 整數），否則 broker 回 `PRECONDITION_FAILED`。
- 同一批佇列同時只能有一個 consumer 版本。
- 回覆格式用 `tests/fixtures` 的正式錄製比對，改動時一併更新測試。
- 密碼與連線字串只放 k8s Secret／環境變數，不進 Git。
