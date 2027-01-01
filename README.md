# My Cloud

高性能主从网盘 MVP：Rust/Axum 后端、React/TypeScript 前端、PostgreSQL 元数据、内容寻址文件存储。主节点负责写入，多个副本通过认证 API 异步拉取元数据和文件，在每个节点形成独立备份。

## 已实现

- 单管理员登录、Argon2id 密码哈希、带过期时间的随机会话
- 流式上传和下载、SHA-256 去重存储、游标分页、墓碑删除
- 8 MiB 分片、3 路并发上传、自动/手动断点续传、整文件合并校验
- 单范围 206/416 下载和 5 分钟下载票据，支持浏览器原生 Range
- 连续事件序列、认证复制、文件完整性校验、幂等游标
- 副本只读、复制滞后与错误状态、带独立令牌和确认信息的手动提升
- 中文/英文 Web 界面
- 单元、PostgreSQL 集成、双节点 Playwright e2e 和 smoke 测试
- 严格 lint/format、前后端 80% 行/分支覆盖率门禁、密钥和依赖扫描

## 架构

每个节点各有一套 PostgreSQL 和本地 CAS 文件目录，不依赖共享磁盘：

```text
browser ──> primary ──> primary PostgreSQL + CAS
              ^
              │ authenticated pull (events + blobs)
              │
replica ──────┴───────> replica PostgreSQL + CAS
```

上传先写临时文件并计算哈希，原子落盘后再提交文件与复制事件。分片会话仅保存在主节点本地，过期 24 小时；只有完整合并并校验成功的文件才生成 upload 事件，分片过程不会推进复制序号。副本只有成功校验并保存文件后才推进游标。删除只生成墓碑，首版不做物理垃圾回收。节点角色持久化在数据库中，`NODE_ROLE` 只用于首次初始化。

下载使用短期票据而非把文件读入前端 Blob。票据随机生成且数据库只存 SHA-256，绑定单个文件，5 分钟过期并支持多次 Range。logout、主动撤销和文件删除会使后续请求失效；已经开始的流不会被强制中断，过期后的新 Range 需要重新签发票据。应用 tracing 只记录 URI path，不记录 query 或票据。

**一致性边界：**复制是异步的，主节点故障时可能丢失尚未复制的事件。手动提升不能围栏仍在运行的旧主，因此提升前必须停止并隔离旧主，否则会发生脑裂。

## 环境

- Rust 1.88+
- Node.js 22+、pnpm 9+
- Docker 与 Docker Compose
- 运行覆盖率需要 Python 3、`cargo-llvm-cov`、`cargo-audit` 和 `sqlx-cli`

安装开发工具：

```bash
rustup component add rustfmt clippy llvm-tools-preview
rustup toolchain install nightly --profile minimal --component llvm-tools-preview
cargo install sqlx-cli --locked --no-default-features --features rustls,postgres
cargo install cargo-llvm-cov --locked
cargo install cargo-audit --locked
cargo fetch
pnpm install --frozen-lockfile
```

## 双节点快速启动

```bash
cp .env.example .env
# 编辑 .env，替换数据库、管理员、复制和提升四类占位密码
docker compose --env-file .env up --build -d
pnpm test:smoke
```

- 主节点：http://127.0.0.1:8080
- 副本：http://127.0.0.1:8081
- 默认用户名来自 `ADMIN_USERNAME`，密码来自 `.env`

Compose 为两个节点创建独立数据库卷和文件卷。停止服务不会删除数据：

```bash
docker compose --env-file .env down
```

除非明确需要清空全部开发数据，否则不要使用 `down -v`。

## 本地开发

启动仅用于开发的 PostgreSQL（宿主机端口 55432，避免占用已有 5432 服务）：

```bash
docker compose -f compose.dev.yaml up -d
```

配置主节点并运行后端：

```bash
export DATABASE_URL='postgres://mycloud:development-only-password@127.0.0.1:55432/mycloud'
export ADMIN_USERNAME='admin'
export ADMIN_PASSWORD='local-development-password'
export REPLICATION_TOKEN='local-replication-token-32-bytes'
export PROMOTION_TOKEN='local-promotion-token-32-bytes'
export NODE_ROLE='primary'
cargo run -p my-cloud-backend
```

另一个终端运行前端：

```bash
pnpm dev
```

后端自动执行 `backend/migrations/` 中的迁移。Vite 将 `/api` 和 `/health` 代理到 `127.0.0.1:8080`。

## 配置

| 变量                     | 必填     | 默认值           | 说明                                       |
| ------------------------ | -------- | ---------------- | ------------------------------------------ |
| `DATABASE_URL`           | 是       | 无               | 本节点 PostgreSQL URL                      |
| `ADMIN_USERNAME`         | 是       | 无               | 首次初始化的管理员；已有管理员时必须匹配   |
| `ADMIN_PASSWORD`         | 是       | 无               | 至少 12 字节；修改环境变量不会修改已有密码 |
| `REPLICATION_TOKEN`      | 是       | 无               | 至少 32 字节，仅用于节点复制               |
| `PROMOTION_TOKEN`        | 是       | 无               | 至少 32 字节，仅用于手动提升               |
| `NODE_ROLE`              | 否       | `primary`        | 首次初始化角色：`primary` 或 `replica`     |
| `PRIMARY_URL`            | 副本必填 | 无               | 主节点 HTTP(S) 地址                        |
| `BIND_ADDR`              | 否       | `0.0.0.0:8080`   | 监听地址                                   |
| `DATA_DIR`               | 否       | `./data/blobs`   | CAS 与临时文件目录                         |
| `WEB_DIST`               | 否       | `./web/dist`     | 前端静态文件目录                           |
| `MAX_UPLOAD_BYTES`       | 否       | `1073741824`     | 单文件上传上限                             |
| `SESSION_TTL_HOURS`      | 否       | `24`             | 服务端会话有效期                           |
| `REPLICATION_BATCH_SIZE` | 否       | `50`             | 每批事件数，最大 500                       |
| `REPLICATION_POLL_MS`    | 否       | `1000`           | 副本轮询间隔                               |
| `RUST_LOG`               | 否       | 应用和 HTTP info | 结构化日志过滤                             |

真实 `.env` 已被 `.gitignore` 排除，只提交 `.env.example`。生产环境应在反向代理启用 TLS，限制 `/internal/replication/*` 的网络访问，并使用独立、随机且足够长的三类密钥。

## 多机部署

1. 每台机器部署同一应用镜像，并为每个节点配置独立 PostgreSQL 和持久化 `DATA_DIR`。
2. 只初始化一个 `primary`。其他节点使用 `NODE_ROLE=replica`，并把 `PRIMARY_URL` 指向主节点。
3. 所有节点首次启动时使用相同的管理员凭据；复制和提升令牌也必须在集群内匹配。
4. 副本从空事件历史开始同步，首次同步会拉取全部文件。后续可添加更多副本，每个副本保存完整事件历史和文件。
5. 用 `/health/ready` 做就绪检查，用节点状态页或 `/api/v1/node/status` 检查 `lagSeq` 和 `lastError`。

## 手动切换

1. **停止并隔离旧主节点**，确保其不能再接受写入。
2. 比较所有副本的 `appliedSeq`，选择数值最大的副本。若副本历史不完整，先让其在旧主可用时追平。
3. 在该副本的节点状态页选择“提升为主节点”，输入独立提升令牌。API 要求当前 `clusterId`、`epoch` 和 `promote:<cluster-id>:<epoch>` 确认字符串。
4. 提升后角色变为 `primary`，`epoch` 加一，事件序号继续递增。
5. 把其他副本的 `PRIMARY_URL` 改为新主并重建其容器/进程。新主会提供游标处的事件 hash；历史连续时副本接受新 epoch，历史分歧时拒绝同步。
6. 旧主不能直接把角色改成副本重新加入。保留需要的数据后，重建其数据库与副本目录，再按全新副本初始化。

## 测试与质量门禁

```bash
pnpm format:check
pnpm lint
pnpm typecheck
pnpm test:unit
pnpm test:integration
pnpm coverage
pnpm audit:deps
pnpm build
```

- 集成测试创建独立临时 PostgreSQL 数据库，默认连接上面的 55432 开发库；CI 使用 `DATABASE_URL` 覆盖。
- 前后端 unit+integration 的行和分支覆盖率均要求至少 80%。完整覆盖率要求开发数据库可用。
- Husky 提供 pre-commit、pre-push 和 commitlint；`.codebuddy/` 禁止绕过 git hooks 并保护质量配置。
- CI 配置位于 `.github/workflows/ci.yml`，另有 Dependabot、gitleaks 和依赖审计。

双节点运行后执行 smoke 和真实浏览器测试：

```bash
pnpm --filter web exec playwright install chromium
pnpm test:smoke
pnpm test:e2e
```

若本机已安装 Chrome，可用 `PLAYWRIGHT_CHANNEL=chrome pnpm test:e2e` 直接复用，无需下载 Chromium。

也可用 `PRIMARY_URL`、`REPLICA_URL` 和 `E2E_ADMIN_PASSWORD` 指向其他测试环境。

## API 摘要

- `POST /api/v1/auth/login`、`POST /api/v1/auth/logout`、`GET /api/v1/auth/session`
- `GET/POST /api/v1/files`、`GET /api/v1/files/{id}/content`、`DELETE /api/v1/files/{id}`
- `POST /api/v1/files/{id}/download-ticket`、`DELETE /api/v1/download-tickets/{ticketId}`
- `POST /api/v1/uploads`、`GET /api/v1/uploads/{id}`、`PUT /api/v1/uploads/{id}/chunks`、`POST /api/v1/uploads/{id}/complete`
- 下载支持 `Range: bytes=start-end`、`bytes=start-`、`bytes=-suffix`；不合法或不可满足范围返回 416
- `GET /api/v1/node/status`、`POST /api/v1/node/promote`
- `GET /health/live`、`GET /health/ready`
- 复制专用：`GET /internal/replication/changes`、`GET /internal/replication/blobs/{sha256}`

## 首版限制

单管理员、扁平文件列表；不包含自动选主/fencing、秒传、文件夹、分享、多用户权限、S3 适配和物理垃圾回收。浏览器会话令牌仅保存在内存中，刷新页面后需要重新登录；断点续传状态保留在当前页面会话内，不支持跨浏览器重启恢复。
