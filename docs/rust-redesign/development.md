# Rust 版开发与验收

Cargo 工作区包含三个包。iqunix-device 提供 macOS IOHID、模拟传输和 VIA 协议。iqunix-core 负责设备连接、定义、校验、备份、Git 和断线草稿，iqunixctl 与它一起构建。iqunix-desktop 是 Slint 客户端。旧 Swift 应用与 Rust 版分开打包。

## 本地开发

使用 Rust stable、macOS Command Line Tools。用 rustup 安装后，如果当前终端找不到 cargo，先执行 `source "$HOME/.cargo/env"`。

```sh
cargo test --locked -p iqunix-core -p iqunix-device
cargo clippy --locked -p iqunix-core -p iqunix-device --all-targets -- -D warnings
cargo build --locked -p iqunix-core
target/debug/iqunixctl check-definitions
target/debug/iqunixctl lookup-definition 320f 5055
```

以上检查不需要实体键盘。Git 测试创建独立临时仓库。全量解析只说明定义文件可以读取，不能证明每个型号的设备行为。

## 连接与备份

`devices` 列出设备 ID。默认选择单一有线 MQ80。多设备使用 `iqunixctl --device ID info`。其他型号仅允许通过已匹配定义读取，重复匹配时先消除歧义。用 `import-definition FILE` 导入用户 JSON。MQ80 写入路径固定使用 8 × 16 矩阵与专用灯效参数。

- `info`、`selftest`、`dump`、`lighting` 查询当前状态。
- `backup FILE` 在 MQ80 上读取键位、灯效和宏原始数据，已有同名文件时停止。宏可能含私人内容，请保管好备份。
- `check-backup FILE` 离线检查格式和矩阵。
- `restore FILE --yes` 和 `lighting --brightness N` 会修改设备。恢复时不写宏。每次有变更先生成本地备份，再写入、回读。中途拔线可能导致部分修改生效，请重新读取后核对。
- JSON 采用 Swift 版 format 1。默认目录为 `~/Library/Application Support/IQUNIX-DRIVE/Backups`。草稿不保存宏。

## Git 操作

只链接专用备份仓库，提交范围为仓库的备份子目录，包含其中所有变更。首次链接空目录将初始化本地仓库。远端只在明确发起相应命令时访问。

| 命令 | 行为 |
| --- | --- |
| `git-link DIR` / `git-clone REMOTE DIR` | 链接本地目录或克隆后链接 |
| `git-status` | 查看仓库状态和实际备份目录 |
| `git-backup` | 读取设备快照并本地提交，不导出宏；不带 `--push` 时不会推送（包括自动推送配置） |
| `git-commit` | 只提交备份目录中已有的变更，不连接设备，也不会推送 |
| `git-backup --push` / `git-push` | 新增备份后推送，或单独推送已有提交 |
| `git-pull` | 只允许快进更新 |
| `git-unlink` | 解除链接，保留仓库和备份文件 |

## macOS 打包

运行 `./scripts/rust-app.sh`。脚本构建 release，将定义库和辅助 CLI 放进应用，执行本机临时签名与签名校验，输出到 `dist/rust/`（应用与 zip 压缩包）。与旧版使用不同的 bundle ID，输入监控权限可能需要重新授权。此流程不包含 Apple 公证或对外发布。
