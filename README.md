# RustKodo Browser

七牛 Kodo 对象存储的桌面客户端，用 Rust + Tauri 2 + Vue 3 重写，专门解决**海量碎文件下载**：多线程并行拉取、百万级文件不崩、每个任务一份本地清单库，断网、崩溃、重启后按清单续传，以后还能做增量同步。

> 参考 [qiniu/kodo-browser](https://github.com/qiniu/kodo-browser) 的使用场景，独立实现，不含其代码与标识。M&J Group · 473276@qq.com

## 和上游相比解决了什么

| 问题 | 上游 kodo-browser 2.3.3 | RustKodo |
| --- | --- | --- |
| 量大就崩 | 每个文件一个内存任务对象，不分页 | 清单存 SQLite，调度器按批从库里取，内存与文件数无关（百万文件峰值 51 MB） |
| 碎文件慢 | 目录串行递归列举；默认并发 1，上限 5；每个任务新建客户端 | 按子目录并行列举，平铺大目录按首字符拆段并行列举，边列边下；小文件默认 64 并发、慢启动自适应到 512；32 个连接池分摊请求（不挤在一条 HTTP/2 连接上） |
| 中断后 | 进度存在 kv 文件里，恢复有 bug | 每个文件的状态和大文件分片进度都在清单里，强杀后继续 |
| 增量 | 无 | 重新列举时按 etag/大小对比，只下新增和变化的；远端删除的标记出来，可确认后同步删除本地 |
| 限流 | 无 | 遇到 429/503 自动降并发（AIMD），恢复后再升 |

基准与验收记录见 [docs/v1/BENCHMARK.md](docs/v1/BENCHMARK.md)。

## 截图

| | |
| --- | --- |
| ![文件浏览](docs/screenshots/files-light.png) 文件浏览：多选、目录直接下载 | ![传输中心](docs/screenshots/transfer-live-light.png) 传输中心：实时速度、并发、清单分页；顶部标出当前位置（传输 › 下载 › 任务 › 选项卡） |
| ![深色](docs/screenshots/transfer-live-dark.png) 深色主题：点暂停后显示"正在暂停" | ![失败聚合](docs/screenshots/transfer-failed.png) 失败按原因聚合，给出处理建议 |
| ![同步删除确认](docs/screenshots/transfer-deleted-confirm.png) 远端已删除：输入数量确认后才删除本地 | ![下载对话框](docs/screenshots/download-dialog.png) 下载选项 |
| ![设置](docs/screenshots/settings-transfer.png) 传输设置 | ![账号](docs/screenshots/setup.png) 添加账号（公有云 / 私有云 / S3 兼容） |
| ![速度诊断](docs/screenshots/diagnose-light.png) 速度诊断：目标盘类型、USB 版本、磁盘与网络分别测速 | ![速度诊断深色](docs/screenshots/diagnose-dark.png) 诊断结论与建议（深色） |
| ![先存本地再转存](docs/screenshots/download-staging.png) 保存方式：先存本地再转存 | ![打包保存](docs/screenshots/download-archive.png) 保存方式：打包保存 |
| ![转存进度](docs/screenshots/transfer-staging.png) 传输中心显示待转存和已转存数量 | |
| ![窄屏](docs/screenshots/mobile-transfer.png) 窄窗口 | ![真实应用](docs/screenshots/real-app-linux.png) Linux 真实应用下载 3,000 个文件 |

## 功能

- **账号**：七牛公有云、私有云（自定义 UC 地址）、S3 兼容端点；密钥存系统钥匙串，多账号切换
- **文件**：空间列表、目录浏览（虚拟列表，百万行不卡）、按前缀筛选、新建目录/空间、拖拽上传、获取签名链接
- **批量操作**：删除、移动、复制、重命名（含目录）、修改存储类型、解冻归档；目录自动展开，1,000 条一批
- **下载**：文件或整个目录；按清单文件（每行一个 key 或 CSV）下载；大文件按 Range 分片并行；可选 qetag 校验；限速
- **保存方式**：直接保存；先存本地再转存（先下到本机硬盘，后台按目标盘能承受的速度搬过去，可暂停续搬）；打包保存（小文件顺序写进 tar 分卷，适合写小文件很慢的移动硬盘）
- **传输中心**：任务列表、进度与速度、清单分页查看与搜索、失败原因聚合与单条/全部重试、导出 CSV、校验本地文件、增量同步、远端已删除列表与确认后同步删除
- **上传**：文件与目录、表单上传与分片上传 v2、断点续传、增量上传
- **设置**：保存目录、同时任务数、并发、分片、重试、限速、主题（浅/深/跟随系统）、六种鉴色主题色、简体/繁体/英文/日文
- **升级**：启动后与每 6 小时检查签名的升级策略；可选升级与不可关闭的强制升级

## 命令行

```sh
export RUSTKODO_AK=... RUSTKODO_SK=...
rustkodo buckets
rustkodo download my-bucket photos/ -d ~/Downloads/photos --max-concurrency 512
rustkodo download my-bucket --keys-file keys.csv -d ~/Downloads/list
rustkodo download my-bucket photos/ -d /Volumes/USB/photos --save-mode staging   # 先存本地再转存
rustkodo download my-bucket photos/ -d /Volumes/USB/photos --save-mode archive   # 小文件打包成 tar 分卷
rustkodo tasks                       # 查看任务和 id
rustkodo resume <id>                 # 中断后继续
rustkodo sync <id>                   # 增量同步；--delete-local 删除远端已删的本地副本（需输入 yes 确认）
rustkodo verify <id>                 # 校验本地文件，缺失/损坏的重新排队
rustkodo diag <id>                   # 速度诊断：目标盘类型/USB 版本、磁盘写入与网络下载测速、瓶颈判断
rustkodo export <id> -o list.csv
rustkodo upload ./dir my-bucket backup/
```

私有云加 `--uc-url`，S3 兼容加 `--s3-endpoint` / `--s3-region`。

## 开发

```sh
npm ci --prefix web
cargo test --workspace                       # 全部测试（含 Mock Kodo 端到端）
npm --prefix web run dev                     # 浏览器预览界面（演示数据）
cd src-tauri && npx --prefix ../web tauri dev
cargo run -p kodo-mock -- --port 9124 --files 3000   # 本地 Mock Kodo（ak/sk: mock-ak/mock-sk）
scripts/stress-million.sh                    # 百万文件压测（先 cargo build --release）
```

目录：`crates/kodo-core`（模型、路径、qetag）、`kodo-client`（Kodo/S3 API）、`kodo-manifest`（SQLite 清单）、`kodo-transfer`（调度与传输引擎）、`kodo-mock`（测试服务）、`kodo-cli`、`src-tauri`（桌面后端）、`web`（Vue 3 界面）。计划与决策在 `docs/v1/`。

## 发布与强制升级

`Actions → Release → Run workflow`，填写版本号；勾选 **force** 时本次版本成为最低支持版本，旧客户端会弹出不可关闭的升级窗口。发布前需要配置：

- 仓库 Secret `TAURI_SIGNING_PRIVATE_KEY`（及 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`）：`npx tauri signer generate` 生成，私钥另行备份
- 仓库 Variable `TAURI_UPDATER_PUBKEY`：对应公钥

两者未配置时仍会产出安装包，但不带升级能力。macOS 签名公证、Windows 代码签名尚未配置。

## 许可

Apache-2.0
