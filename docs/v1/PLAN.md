# RustKodo Browser v1 重写计划

> 状态：计划稿，待拍板（见第 9 节）。拍板后就地更新本文件，决策另记 `DECISIONS.md`，进度记 `PROGRESS.md`。
> 上游参考：[qiniu/kodo-browser](https://github.com/qiniu/kodo-browser) v2.3.3（Electron 18 + React + kodo-s3-adapter-sdk，Apache-2.0）。重写为全新实现，不复制上游代码；沿用的交互与文案按 Apache-2.0 保留署名。

## 1. 目标与验收链路

**核心任务**：用户登录七牛 Kodo（或私有云/S3 兼容端点）→ 浏览桶和目录 → 选择任意规模的目录（百万级碎文件）下载到本地 → 中途断网、退出、崩溃、重启后按本地清单继续 → 远端有新增或修改时只补增量。

**一条验收样例（v1 必须通过）**

1. 准备测试桶：100 万个 1–64 KB 小文件 + 200 个 100 MB–5 GB 大文件，目录深度 1–8 层。
2. 选中桶根目录下载到本地。客户端开始下载的同时继续列举，不等列举结束。
3. 下载过程中强杀进程（kill -9）两次、断网 5 分钟一次。
4. 重启后自动从清单恢复：已完成的文件不重下，大文件从已完成分片续传。
5. 完成后在远端新增 1,000 个、修改 100 个、删除 50 个文件，执行"增量同步"：只下载 1,100 个，被删的 50 个标记为"远端已删除"（默认不删本地）。
6. 全程内存峰值 < 500 MB，UI 不卡顿，最终逐文件校验（大小 + etag/qetag）全部一致。

**量化指标（目标值，P0 基准测试后校准）**

| 指标 | 上游现状（代码推断） | v1 目标 |
| --- | --- | --- |
| 小文件吞吐（≤64 KB，同城网络） | 默认并发 1、硬上限 5，每文件新建客户端 | ≥ 300 文件/秒，并发可调 1–256，自适应 |
| 单任务规模 | 全部任务对象常驻内存，百万级 OOM | 1,000 万条清单，内存与条目数无关 |
| 内存峰值 | 随任务数线性增长 | < 500 MB（与规模无关） |
| 冷启动恢复 1,000 万条清单 | 启动时全部读入内存 | < 2 秒可操作（按需分页读取） |
| 崩溃后数据损失 | 进度依赖内存与频繁写盘 | 最多丢失最后 1 秒内未提交的状态，文件不出现半截 |

## 2. 上游问题诊断（有代码依据）

| # | 问题 | 位置 | 后果 |
| --- | --- | --- | --- |
| 1 | 每个文件一个 `DownloadJob` 对象，放进内存 `Map` + `jobIds` 数组，从不分页 | `src/main/transfer-managers/transfer-manager.ts` | 百万级文件时 worker 进程 V8 堆溢出，"量大就崩"的主因 |
| 2 | 远端目录串行递归列举（每页 1000，一页处理完才拉下一页，子目录逐个 `await`） | `download-manager.ts` `walkRemoteObject` | 列举慢，碎文件场景下列举本身就是瓶颈 |
| 3 | 每个任务启动时 `createQiniuClient` 新建客户端 | `src/common/models/job/download-job.ts:258` | 连接不复用，每个小文件都要重新握手，碎文件极慢 |
| 4 | 默认下载并发 1，worker 硬编码 `maxConcurrency: 5` | `app-preferences.ts`、`src/main/index.ts:295` | 带宽吃不满 |
| 5 | UI 每秒轮询，worker 对全部任务 `map+filter` 后再分页 | `transfer-manager.ts getJobsUiDataByPage`、`transfer-panel/const.ts QUERY_INTERVAL` | O(n)/秒的 CPU 与 IPC，任务越多越卡 |
| 6 | 每完成一个分片/进度就写一次 kv-store | `download-manager.ts onPartCompleted/onProgress` | 写放大，磁盘与 CPU 抖动 |
| 7 | 恢复任务时遇到已存在的任务用了 `return` 而非 `continue` | `download-manager.ts:112` | 后面的任务不再恢复，"任务丢了" |
| 8 | `uncaughtException` 只打印日志，没有隔离与自愈 | `download-worker.ts` | 一个异常可能留下不一致状态 |
| 9 | 无"清单"概念：任务即清单，清空/崩溃后无法对比远端做增量 | 整体设计 | 增量只能全量重来或手工挑选 |

## 3. 技术选型

| 层 | 选择 | 理由 |
| --- | --- | --- |
| 桌面壳 | Tauri 2 | 体积小、内存低；系列产品既有升级/签名/发布链路可复用 |
| 前端 | Vue 3 + TypeScript + Vite，虚拟列表 | 系列默认栈；传输列表只渲染可见行（待拍板，可改 React） |
| 异步运行时 | tokio（多线程） | 网络并发 + `spawn_blocking` 处理磁盘 I/O |
| HTTP | reqwest（rustls，HTTP/1.1 keep-alive + HTTP/2），全局共享连接池 | 修复问题 3，小文件吞吐关键 |
| Kodo 接口 | 自研薄客户端 `kodo-client`：UC 区域查询、list v2/v1、rs 批量操作、分片上传 v2、私有链接签名 | 官方 `qiniu-sdk` 0.2.4 自 2023-12 未更新；签名算法参照它实现并做对比测试 |
| S3 兼容模式 | 同一 trait 下的 S3 后端（aws-sdk-s3 或 reqwest + SigV4） | 上游支持 Kodo/S3 双模式，私有云依赖 S3 |
| 本地清单库 | SQLite（rusqlite，bundled，WAL 模式），单写线程 + 多读连接 | 单文件、事务、索引分页、可导出；崩溃安全 |
| 校验 | qetag（七牛 etag 算法）+ CRC32/MD5 可选 | 增量判定与完整性验证 |
| 日志 | tracing + 滚动文件 | 诊断导出默认脱敏 |
| CLI | `rustkodo` 命令行，与 GUI 共用引擎 | 服务器/无人值守批量下载，也是引擎的测试入口 |

## 4. 架构

```
crates/
  kodo-core/       领域模型：Task、Item、ItemState、增量对比规则、qetag；无 I/O
  kodo-client/     Kodo/S3 接口适配：鉴权签名、区域、列举、下载 URL、上传、rs 批量
  kodo-manifest/   SQLite 清单库：schema、迁移、批量写、分页查询、导入导出
  kodo-transfer/   传输引擎：列举器、调度器、下载/上传 worker 池、限速、重试、进度
  kodo-cli/        命令行入口
src-tauri/         Tauri 命令（本地 API）、事件推送、凭据存储、升级
web/               Vue 3 前端
```

### 4.1 清单库（回答"下载清单存本地库，按清单下载"）

每个下载/上传任务对应一份清单，存在 `应用数据目录/manifests/<task_id>.sqlite`（一任务一库，删任务即删文件，互不锁竞争）。

```sql
-- 任务元信息
task(id, kind, profile_id, bucket, region, prefix, dest_dir,
     options_json, status, created_at, last_listed_at, list_generation)

-- 列举进度：按前缀拆分，可断点续列
list_cursor(prefix PRIMARY KEY, marker, done, generation)

-- 清单条目：一个远端对象一行
item(id INTEGER PRIMARY KEY, key TEXT UNIQUE, size, etag, mtime, storage_class,
     state,          -- pending / running / done / failed / skipped / remote_deleted / need_restore
     attempts, last_error, local_rel_path, bytes_done,
     seen_generation, -- 最近一次列举看到它的代次，用于识别远端删除
     updated_at)
CREATE INDEX item_state ON item(state, id);

-- 大文件分片续传
part(item_id, idx, offset, len, done, PRIMARY KEY(item_id, idx))

-- 运行日志摘要（失败原因聚合）
event(ts, level, item_id, code, message)
```

**写入策略**：所有写操作发给单个"清单写线程"，攒批（≤1,000 条或 ≤200 ms）在一个事务里提交；WAL 模式下 UI 分页查询不被阻塞。进度只在"分片完成/文件完成"时落库，字节级进度只在内存里聚合推给 UI。

**按清单下载**：调度器只从库里取 `state='pending'` 的下一批（`WHERE state='pending' AND id > ? ORDER BY id LIMIT 512`），内存里永远只有"正在跑的 + 下一批"，与总条目数无关。

**增量同步**：
1. `list_generation += 1`，重新列举，按 `key` upsert：新对象 → 插入 pending；`etag` 或 `size` 变化 → 置回 pending 并清空分片；未变 → 只更新 `seen_generation`。
2. 列举完成后 `seen_generation < 当前代次` 的行标记为 `remote_deleted`，默认不删本地，界面可选"同步删除"（二次确认）。
3. 本地校验（可选"快速"按大小+mtime，"严格"按 qetag）：本地文件被删或损坏的行置回 pending。

**导入/导出**：清单可导出 CSV/JSONL（key、size、etag、状态、本地路径）；也可导入一份 key 列表（例如运营给的文件清单）直接生成下载任务，跳过列举。

### 4.2 传输引擎（回答"碎文件多线程快速拉"）

```
列举器池(N) ──有界通道──▶ 清单写线程 ──SQLite──▶ 调度器 ──▶ 小文件池(高并发)
     ▲                                              └──▶ 大文件池(分片并行)
     └── 子前缀拆分（delimiter="/" 发现子目录后并行列举）
```

- **边列边下**：列举到的条目一入库调度器就能取到，不等列举结束。
- **并行列举**：用 `delimiter=/` 发现子目录后放进前缀队列，由 4–16 个列举 worker 并行拉取；平铺目录（单层百万文件）按 marker 顺序列举，同时下载不受影响。每个前缀的 marker 落库，断点续列。
- **两级 worker 池**：
  - 小文件池（< 分片阈值，默认 4 MB）：默认 64 并发，可调 1–256，单次 GET 直接流式写盘。
  - 大文件池：默认 4 个文件 × 每文件 8 个 Range 分片并行，分片完成即落库。
- **自适应并发（AIMD）**：持续成功时并发 +1，遇到 429/503/超时则减半并退避，避免把源站或本地网络打爆。
- **共享连接池**：全局一个 reqwest Client，按域名复用连接；私有链接在本地签名，不额外请求。
- **全局限速**：令牌桶，上传/下载分开。
- **重试**：指数退避 + 抖动，按错误分类（网络、5xx 可重试；403/404、本地无空间不重试并给出原因）。
- **磁盘写入**：写 `文件名.kodotmp` → 校验大小（可选 qetag）→ `rename`；目录创建做缓存，避免每个文件都 `stat`；文件名按平台清洗，Windows 长路径（`\\?\`）与大小写冲突（macOS/Windows）检测后重命名或报错。
- **文件句柄**：并发上限同时受打开文件数约束，macOS/Linux 启动时尝试提高 `RLIMIT_NOFILE`。

### 4.3 防崩溃设计（回答"量大客户端崩掉"）

1. **内存与规模解耦**：条目只在 SQLite 里，内存只有有界通道里的固定批次；UI 列表通过 SQL 分页 + 虚拟滚动读取。
2. **UI 与引擎解耦**：引擎每 250 ms 推一次聚合快照（总数、各状态计数、速度、当前运行的前 N 个），不推逐文件事件；UI 卡顿不会反压引擎。
3. **任务隔离**：每个文件传输是独立的 tokio 任务，panic 被 `JoinSet` 捕获后记为该条目失败，不影响其他条目；引擎主循环有看门狗。
4. **崩溃可恢复**：任何时刻被强杀，重启后 `running` 状态的条目回到 `pending`，`.kodotmp` 半成品按分片表续传或删除重下。
5. **资源保护**：磁盘剩余空间低于阈值暂停任务并提示；SQLite 定期 `wal_checkpoint`；日志滚动上限。
6. **压力测试作为门禁**：CI 用本地 mock Kodo 服务（Axum 实现列举/下载/上传接口）跑 100 万条目压测，断言内存峰值与完成率。

### 4.4 功能范围（与上游对齐）

| 模块 | v1 | 说明 |
| --- | --- | --- |
| 登录：AK/SK、历史 AK、私有云端点、S3 兼容模式 | ✅ | 密钥存系统钥匙串（keyring），不明文落盘 |
| 桶：列表、创建、删除、备注 | ✅ | |
| 文件浏览：分页/懒加载、搜索前缀、书签、外部路径 | ✅ | |
| 下载（含增量同步、按清单、导入 key 列表） | ✅ | 本次重点 |
| 上传（并行遍历本地目录、分片 v2、断点续传、跳过已存在） | ✅ | 与下载共用清单库与引擎 |
| 复制/移动/重命名/删除（rs batch 批量） | ✅ | 批量操作同样走清单，可续 |
| 存储类型修改、归档解冻 | ✅ | |
| 外链生成、目录分享链接 | ✅ | |
| 文件预览（文本/图片/音视频）、在线编辑小文本 | ⏩ v1.1 | |
| Deep link（kodo-browser:// 协议） | ⏩ v1.1 | |
| 多语言 | ✅ | 简中、繁中、英文、日文 |
| 强制升级 | ✅ | 首个发行版内置（签名策略 + updater） |

## 5. 分阶段计划

每阶段结束：CI 绿、PROGRESS 记一行、可演示。

| 阶段 | 内容 | 可检查结果 |
| --- | --- | --- |
| P0 骨架与基准 | workspace、CI（fmt/clippy/test）、mock Kodo 服务、`kodo-client` 鉴权/列举/下载 | CLI 能列出真实桶并下载单个文件；mock 服务可生成百万条目 |
| P1 清单库 + 下载引擎（CLI 先行） | `kodo-manifest` schema/批量写/分页；`kodo-transfer` 并行列举、两级 worker 池、AIMD、重试、续传 | `rustkodo download` 通过第 1 节验收样例（mock + 真实小规模桶），出基准报告 |
| P2 增量与按清单 | 代次增量、远端删除识别、本地校验、导入/导出 | 验收样例第 5 步通过 |
| P3 桌面骨架 + 效果图 | 先出界面效果图（鉴色令牌，浅/深色）待你确认；然后 Tauri 壳、登录、桶/文件浏览 | 效果图确认后，可登录并浏览 |
| P4 传输界面 | 任务列表虚拟滚动、筛选（失败/运行/完成）、失败原因聚合、单条重试、暂停/继续、设置页（并发、限速、分片） | 百万条目任务界面流畅，截图入 `docs/screenshots/` |
| P5 上传与文件操作 | 上传引擎、批量复制/移动/删除、存储类型、解冻、外链 | 功能矩阵 v1 项全部接通 |
| P6 打包与升级 | macOS（ARM64/Intel）、Windows x64、Linux（AppImage/DEB）；签名、强制升级、GitHub Release | 安装包冒烟 + 旧版→强制升级→新版跑通 |

建议先做 P0–P2（纯 Rust + CLI），把"快"和"不崩"用数据证明，再做界面。

## 6. 测试与验收

- 单元：qetag、签名、增量对比、状态机、文件名清洗、AIMD。
- 集成：mock Kodo 服务注入延迟、429/503、断连、截断响应；强杀进程后恢复。
- 压测（CI 定期 + 手动）：100 万 × 小文件、平铺单目录 100 万、深层目录、5 GB 大文件；记录吞吐、内存峰值、完成率。
- 真实环境：用户提供测试桶（只读 AK 即可）跑验收样例，报告按"源码测试 / mock 压测 / 真实桶 / 安装包"分级。

## 7. 风险

| 风险 | 应对 |
| --- | --- |
| Kodo 列举接口对高并发列举限流 | 列举并发独立可调，429 自动退避；平铺目录无法并行时以"边列边下"弥补 |
| 本地磁盘成为瓶颈（机械盘/NAS、杀毒软件扫描小文件） | 写入并发与网络并发分开限制；Windows 提示把目标目录加入 Defender 排除 |
| 私有云/S3 兼容差异 | Kodo 与 S3 两套后端都对 mock 和真实端点跑同一组契约测试 |
| 七牛签名/区域接口变更 | 签名与 UC 查询集中在 `kodo-client`，对照官方文档与 qiniu-sdk 的测试向量 |
| 迁移旧客户端数据 | v1 不读上游 kv-store；提供"从旧版导入书签/AK 历史"（可选，P5） |

## 8. 交付物

- 源码：本仓库 `claude/...` 分支 → PR 合并到 `main`
- CLI 二进制 + 桌面安装包（macOS/Windows/Linux）
- `docs/v1/` 计划、决策、进度、基准报告；`docs/screenshots/`

## 9. 待拍板

1. **前端框架**：Vue 3（系列默认，推荐）还是沿用上游的 React？
2. **是否先 CLI 后界面**（P0–P2 先交付 `rustkodo` 命令行，推荐）？
3. **远端删除时**默认"只标记不删本地"（推荐）还是同步删除？
4. **测试桶**：能否提供一个可读的测试桶/AK 用于真实环境验收（P1 需要）？是否需要支持私有云和 S3 兼容模式（影响 P0 范围）？
5. **品牌与署名**：产品名 "RustKodo Browser"、署名 M&J Group，是否与七牛官方区分显示（不使用七牛 Logo）？
