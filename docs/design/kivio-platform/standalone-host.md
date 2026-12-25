# 独立运行 Kivio

`kivio up` 在前台启动服务。它运行 Chat、内置代理、外部 CLI 适配器、Bot、定时任务、编排队列、IM、HTTP 和 WebSocket。服务端无需 Tauri、WebView 或显示服务。外部 CLI 仍需在执行机器上安装和配置。截图、Lens、全局快捷键、系统 OCR、托盘、桌面通知和本地预览窗口由桌面版提供。

## 构建与运行

在仓库根目录执行。带网页版本需要 Rust、平台编译工具、Node.js 和 npm。验证脚本使用 Node.js 22 或更高版本。

```sh
npm ci
npm run build:host
./src-tauri/target/host/kivio up --data-dir "$HOME/.kivio-server" --port 3773
```

Windows 使用对应的 `kivio.exe`。复制到同平台的其他机器时保留可执行文件旁的 `skills`、`plugins`、`licenses` 和 `word` 目录。网页在编译时嵌入。运行时无需前端开发服务器，也不从当前工作目录加载网页。

另开终端查看状态和生成临时配对码。使用网页时打开 `http://127.0.0.1:3773`。默认只绑定回环地址，显式传入 `--lan` 才监听局域网。

```sh
./src-tauri/target/host/kivio status --data-dir "$HOME/.kivio-server" --json
./src-tauri/target/host/kivio pair --data-dir "$HOME/.kivio-server"
```

仅需服务接口时可以直接用 Cargo 构建。仓库中没有 `dist/index.html` 时，网页入口返回 HTTP 503，接口照常工作。若已构建前端，Cargo 会嵌入现有产物。

```sh
cargo build --manifest-path src-tauri/Cargo.toml --locked --profile host --no-default-features --bin kivio
```

## 目录所有权与退出

- 保持所有命令的 `--data-dir` 一致。省略时使用 `KIVIO_DATA_DIR` 或该版本的默认应用数据目录。示例使用独立目录，避免改动现有桌面数据。
- 同一目录只有一个执行宿主。再次执行 `up` 返回退出码 75。先启动后台时，同目录的桌面可连接它。桌面作为客户端不会再次恢复任务或启动调度器。
- 新宿主取得独占锁后清理旧地址，完成恢复并绑定监听端口后才发布地址。端口冲突会终止启动。CLI 检查目录锁和环境身份，使用单次本机证明调用接口。
- 用 Ctrl+C 或 Unix SIGTERM 正常退出。独立宿主先停止接收请求，再清理 IM、编排、MCP 和外部进程，最后释放目录锁。强制结束后可用同一目录重启。对结果未知的写操作，先用原命令编号查证，勿换编号直接重做。

## 代码边界与验收

[命令行入口](../../../src-tauri/src/main.rs)在桌面初始化之前识别 `up`，交给[后台入口](../../../src-tauri/src/daemon.rs)管理 Tokio 运行时和退出信号。[宿主接口](../../../src-tauri/src/host/runtime.rs)提供服务注册、事件订阅和数据目录。[共享生命周期](../../../src-tauri/src/host/lifecycle.rs)负责运行服务。[核心库](../../../crates/kivio-host-core/README.md)负责目录锁、命令受理和轮次等状态。

- 桌面安装包只携带一份业务代码和网页。正常启动时使用 Tauri 窗口和原生 IPC。运行同一程序的 `kivio up` 时直接启动后台，复用内嵌网页，不创建 Tauri 应用、窗口或托盘。这个程序仍链接桌面框架。
- 无图形环境使用 `npm run build:host` 生成的独立程序。它关闭默认的 `desktop` 特性，完全移除 Tauri 依赖。构建时[逐文件压缩网页](../../../src-tauri/src/remote_web/embed.rs)，运行时只解压当前请求的文件。两个构建的输出目录互相独立。

```sh
cargo tree --manifest-path src-tauri/Cargo.toml --locked --no-default-features --edges normal,build --prefix none
npm run test:host -- ./src-tauri/target/host/kivio --require-ui
```

[进程测试](../../../scripts/test-standalone-host.mjs)在临时目录启动服务和本地模拟模型，验证端口冲突、独占锁、配对登录、聊天、Bot 任务、强制退出、重启后重复请求、WebSocket 事件和退出清理。测试 API 版本时省略 `--require-ui`。换成 `--browser` 可追加[双宿主浏览器测试](environments.md#本地验收)，需要 Chromium。[Linux 持续集成](../../../.github/workflows/ci.yml)还检查构建依赖，并在清除显示环境变量后启动独立进程。
