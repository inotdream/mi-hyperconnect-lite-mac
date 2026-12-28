<p align="center">
  <img src="docs/images/logo.svg" width="96" alt="Mi HyperConnect Lite">
</p>

<h1 align="center">小米互联轻量版 · Mi HyperConnect Lite (macOS Edition)</h1>

<p align="center">
  <b>Rust 原生小米互联桌面端（macOS 深度适配版）</b><br>
  <b>50–60 MB/s 双向互传 · 跨网蓝牙剪贴板 · 无线投屏控屏 · 内置 AI MCP Server · 零官方闭源二进制</b>
</p>

<p align="center">
  <a href="https://github.com/inotdream/mi-hyperconnect-lite-mac">项目主页</a> ·
  <a href="#核心功能">核心功能</a> ·
  <a href="#ai-mcp-控制手机">AI MCP 控机</a> ·
  <a href="#快速安装与打包">安装与打包</a> ·
  <a href="#使用说明与网络场景">网络场景</a> ·
  <a href="#命令行参数">命令行参数</a> ·
  <a href="#常见问题排查">常见问题</a>
</p>

<p align="center">
  <img alt="Platform macOS Apple Silicon" src="https://img.shields.io/badge/macOS-Apple%20Silicon%20Native-007AFF">
  <img alt="Also supports Windows and Linux" src="https://img.shields.io/badge/Cross--Platform-macOS%20%7C%20Windows%20%7C%20Linux-4B5563">
  <img alt="Built-in MCP Server" src="https://img.shields.io/badge/MCP-AI%20Phone%20Control-7C3AED">
  <img alt="Peak Speed 50-60 MB/s" src="https://img.shields.io/badge/Peak%20Speed-50--60%20MB%2Fs-F59E0B">
  <img alt="Daemon RAM ~13-22MB" src="https://img.shields.io/badge/Daemon%20RAM-~13--22%20MB-16A34A">
  <img alt="License MIT" src="https://img.shields.io/badge/License-MIT-0EA5E9">
</p>

> [!IMPORTANT]
> 本项目基于 MIT 开源项目 [Aurum807/mi-hyperconnect-lite](https://github.com/Aurum807/mi-hyperconnect-lite)（已同步至上游 `v2.5.1`）深度扩展 **macOS 原生适配、CoreBluetooth 蓝牙跨网发现、无线投屏与内置 MCP Server**；底层协议与 framing 参考 [ZeroFormStudio/HyperClix](https://github.com/ZeroFormStudio/HyperClix) 与 `skywind3000/kcp`（详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)）。

---

## 核心功能

### 1. 高速双向文件互传（含全局拖拽闪传浮窗）
- **局域网 8 通道加密传输 + 可选 Wi-Fi Direct**：默认走局域网 8 通道 `AES-128-GCM` 加密 MiExpress TCP（不断开 Wi-Fi），也可在设置中开启高速直连（5 GHz SoftAP），峰值速度可达 **50–60 MB/s**。
- **彻底解决国行 HyperOS 兼容问题**：修复 macOS BSD Socket `EISCONN (os error 56)`，通过 `networksetup` 声明 `WifiCapabilities` 消除国行 **`36018`** 拒收错误。
- **全局拖拽自动弹出「小米闪传」浮窗（Drop Pocket）**：无需辅助功能权限，通过 `NSPasteboardNameDrag` 监听访达/桌面拖起文件动作，自动在屏幕顶部弹出置顶小窗；松手即发，取消拖拽或发送完成自动收起。
- **原生来文件确认弹窗**：收到手机发来的文件时弹出 macOS 原生「拒绝 / 接收」弹窗，多台设备同时发文件自动串行排队处理。

### 2. 跨设备剪贴板（支持 Wi-Fi 与蓝牙跨网同步）
- **同局域网**：支持文字与图片双向无回声实时同步。
- **跨网络（蓝牙 BLE）**：基于 macOS **CoreBluetooth（`btleplug`）** 主动扫描同账号小米设备（`0xFCC0`/`0xFC66` + 账号 UID 哈希过滤）。即使手机走 **5G 流量**、Mac 连公司 Wi-Fi（甚至开着 **Clash/VPN `utun*` TUN**），只要在蓝牙范围内即可自动建链并同步文字剪贴板。
- **个人热点主机自动发现**：Mac 连手机个人热点时，自动通过蓝牙握手换取热点网关上的 Lyra 端口并升级为局域网直连，解决热点主机不广播 mDNS 的问题。
- **原生毛玻璃通知条（HUD）**：剪贴板同步与传输完成时在屏幕右上角弹出原生 AppKit 毛玻璃提示条（不抢焦点、无需通知权限、勿扰模式照常可见）。

### 3. 无线投屏与键鼠控屏（macOS）
- 支持通过小米 `CAST` 控制通道 + `WFD`（RTSP/RTP + H.264/HEVC + FFmpeg 解码）将手机屏幕无线投屏至 Mac 独立窗口。
- 支持鼠标点击、拖拽滑动、滚轮滚动，以及窗口底部 **返回 / 主页 / 多任务** 导航按键，自动跟随手机横竖屏旋转。
- 仅蓝牙连接时点击投屏会立即给出清晰的中文提示（需同 Wi-Fi 或连手机热点），避免干等超时。

### 4. 原生 macOS 体验与极低资源占用
- **Apple HIG 浅色分区界面**：`480 × 620` Inset-Grouped 风格，清晰分为 **「设备与传输」「传输与剪贴板」「通用」** 三个标签页，设备卡片明确标注 `● 局域网已连接` 与 `● 蓝牙已连接 · 跨网文字剪贴板`。
- **菜单栏轻驻留**：后台守护进程（`--daemon`）以 `Accessory` 模式静默驻留菜单栏，关闭设置窗口即释放全部 GPU 与字体内存，常驻内存仅约 **13–22 MB**，支持 `LaunchAgent` 开机自启。
- **多设备同时在线**：支持同时连接多台手机 / 平板并独立维护剪贴板与传输会话。

---

## AI MCP 控制手机

`mi-hyperconnect` 内置标准 **MCP（Model Context Protocol）JSON-RPC 2.0 stdio Server**，通过本地双向 HMAC 鉴权 IPC 复用后台已认证会话，可让 **Antigravity / Claude Desktop / Cursor / Codex** 等 AI 客户端直接“看懂”手机屏幕并操控手机。

### 提供的 MCP 工具（共 9 个）

| 工具名 | 说明 | 所需连接 |
| :--- | :--- | :---: |
| `list_devices` | 列出已发现/已连接设备及当前能力（`lan` / `ble` / `direct`） | Wi-Fi / 蓝牙 |
| `phone_screenshot` | 截取当前手机实时画面（JPEG + 像素尺寸与横竖屏信息） | 同 Wi-Fi / 热点 |
| `phone_tap` | 点击屏幕（`0..1` 归一化比例或像素坐标均可） | 同 Wi-Fi / 热点 |
| `phone_long_press` | 长按屏幕（默认 600ms，支持 100–3000ms） | 同 Wi-Fi / 热点 |
| `phone_swipe` | 从起点滑动到终点（可配置时长与步数） | 同 Wi-Fi / 热点 |
| `phone_nav` | 发送系统导航键：`back` / `home` / `recents` | 同 Wi-Fi / 热点 |
| `phone_set_clipboard` | 写入 Mac 剪贴板并同步到所有已连接手机（适合输入中文） | Wi-Fi / 蓝牙 |
| `phone_send_file` | 发送本机文件到指定手机 | 同 Wi-Fi / 热点 |
| `phone_stop_mirror` | 关闭无窗口投屏解码器并释放资源（不断开手机连接） | 同 Wi-Fi / 热点 |

### 接入配置示例

在你的 MCP 客户端配置文件中添加：

```json
{
  "mcpServers": {
    "mi-hyperconnect": {
      "command": "/Users/你的用户名/mi-hyperconnect-lite/dist/Mi HyperConnect Lite.app/Contents/MacOS/mi-hyperconnect",
      "args": ["--mcp"]
    }
  }
}
```

> [!NOTE]
> - 启动 MCP 前请先运行 **`Mi HyperConnect Lite.app`**（确保后台守护进程在线）。
> - 首次调用 `phone_screenshot` 或触控工具时，HyperOS 会在手机端弹出一次 **「确认投屏」** 授权框；点击允许后，只要会话不断，AI 即可连续截屏并执行点击、滑动、返回与文字粘贴操作。

---

## 使用说明与网络场景

| 当前网络环境 | 设备发现方式 | 文字剪贴板 | 图片剪贴板 | 双向传文件 | 无线投屏 / AI 控机 |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **同一 Wi-Fi（含代理/TUN 开启）** | mDNS + BLE 辅助 | ✅ | ✅ | ✅ | ✅ |
| **Mac 连手机个人热点** | BLE 握手 + 热点网关 | ✅ | ✅ | ✅ | ✅ |
| **不同网络（如手机 5G + Mac Wi-Fi）** | CoreBluetooth BLE | ✅ | ❌ | ❌ | ❌ |

---

## 快速安装与打包

### macOS（Apple Silicon，推荐）

环境依赖：macOS 12+、Xcode Command Line Tools、`rust`（≥ 1.92）、`protobuf`（`protoc`）、`ffmpeg`（投屏与 MCP 截图解码需要）。

```bash
# 1. 安装依赖
brew install rust protobuf ffmpeg

# 2. 克隆仓库并一键编译打包 .app（自动生成图标、本地网络/蓝牙权限声明并 ad-hoc 签名）
git clone https://github.com/inotdream/mi-hyperconnect-lite-mac.git
cd mi-hyperconnect-lite-mac
./scripts/package-macos.sh

# 3. 启动应用（也可拖入 /Applications）
open "dist/Mi HyperConnect Lite.app"
```

首次启动时，请允许系统的 **「本地网络」** 与 **「蓝牙」** 权限请求，并在界面中完成小米账号扫码登录。

### Windows / Linux 从源码编译

```bash
git clone https://github.com/inotdream/mi-hyperconnect-lite-mac.git
cd mi-hyperconnect-lite-mac
cargo test --workspace
cargo build --release
```

Linux 编译需提前安装：`protobuf-compiler pkg-config libgtk-3-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libwayland-dev libdbus-1-dev libxdo-dev`。

---

## 命令行参数

| 命令 | 说明 |
| :--- | :--- |
| `mi-hyperconnect` | 启动/连接后台服务并打开功能设置窗口 |
| `mi-hyperconnect --daemon` | 纯后台单实例守护模式（菜单栏托盘 + BLE/mDNS + 悬浮通知 + IPC） |
| `mi-hyperconnect --settings` | 唤起设置中心（关闭即释放全部 GUI 内存） |
| `mi-hyperconnect --send-ui [路径...]` | 打开发送文件窗口（可预填文件/文件夹） |
| `mi-hyperconnect --drop-pocket` | 拖拽闪传浮窗模式（取消拖拽或发送完成自动关闭） |
| `mi-hyperconnect --mirror <IP:PORT>` | 打开指定已连接手机的无线投屏窗口（macOS） |
| `mi-hyperconnect --mcp` | 以 stdio 模式启动内置 MCP Server（macOS，仅输出 JSON-RPC） |
| `mi-hyperconnect --status` | 查看配置、账号及局域网已发现设备 |
| `mi-hyperconnect --send <文件...>` | 无界面 CLI 直发文件到首个局域网设备 |

---

## 平台功能矩阵

| 功能 | macOS (Apple Silicon) | Windows 10/11 x64 | Linux x86_64 |
| :--- | :---: | :---: | :---: |
| 局域网 mDNS 发现 / 多设备同时在线 | ✅ | ✅ | ✅ |
| 局域网双向互传 / 剪贴板（文字 + 图片） | ✅ | ✅ | ✅ |
| CoreBluetooth 跨网蓝牙发现 & 文字剪贴板 | ✅ | — | — |
| 个人热点主机自动发现（兼容 VPN/TUN） | ✅ | ✅ | ✅ |
| 无线投屏与键鼠控屏（CAST + WFD） | ✅ | — | — |
| 内置 AI MCP Server（`--mcp`） | ✅ | — | — |
| 全局拖拽弹出闪传浮窗（Drop Pocket） | ✅ | —（右键/发送窗口） | — |
| 剪贴板 / 传输通知 | ✅（原生毛玻璃 HUD） | ✅（Win32 圆角悬浮窗） | —（日志） |
| 开机自启 | ✅（`LaunchAgent`） | ✅（`HKCU Run`） | ✅（XDG `.desktop`） |

---

## 架构概览

| Crate | 职责 |
| :--- | :--- |
| `crates/proto` (`mi-proto`) | `prost` 0.14 编译的 Lyra / Auth / Mirror / MiExpress 线协议与 `AES-256-GCM` 帧加密 |
| `crates/core` (`mi-core`) | `MdnsWatcher`、macOS CoreBluetooth BLE 发现与 GATT 链路、KCP/LAN 传输（内置 `skywind3000/kcp`）、P-256 ECDH/ECDSA 双向证书认证、MiShare 双向传输、Universal Clipboard、无线投屏（CAST + WFD RTSP/RTP） |
| `crates/app` (`mi-hyperconnect`) | `--daemon` 守护进程、双向 HMAC 鉴权 loopback IPC、macOS 菜单栏与毛玻璃 HUD、`egui` 浅色界面、投屏窗口与无窗口解码器、内置 `--mcp` stdio 服务端 |

---

## 常见问题排查

- **只通过蓝牙连接时为什么不能投屏或发文件？**
  蓝牙 BLE 带宽仅几十 KB/s，只承载跨网文字剪贴板与设备发现。投屏（高清视频流）和高速文件传输需要手机与 Mac 连接**同一 Wi-Fi** 或让 Mac 连接**手机个人热点**。
- **开了 Clash / VPN（`utun*`）后搜不到设备？**
  已内置过滤 `utun*` 虚拟网卡并在 `route` 被接管时自动回退解析 `netstat` 物理网关；若路由器开启了 AP 隔离，可直接在 Clash 中确保局域网段（`192.168.0.0/16`）直连，或通过蓝牙先建立会话。
- **投屏或 MCP 截图提示解码失败？**
  请确认已通过 Homebrew 安装 `ffmpeg`（`brew install ffmpeg`）。
- **日志位置（macOS）**：
  `~/Library/Application Support/io.aurum807.mi-hyperconnect-lite/logs/daemon.log`（单个文件超过 5 MB 自动轮转）。

---

## 隐私、安全与免责声明

- **端到端认证与加密**：仅连接同一小米账号下的设备，通过小米设备证书双向校验 + P-256 ECDH + AES-GCM 端到端加密；本机账号凭据与私钥保存在受限权限目录（macOS/Linux `0700`/`0600` + `O_NOFOLLOW`，Windows DPAPI + 受保护 DACL）。
- **无第三方服务器**：不包含任何小米官方闭源二进制、DLL 或商标 Logo；不向作者或第三方收集/上传任何文件、截图、剪贴板或账号数据。
- **非官方声明**：本项目为个人开源、非商业的独立兼容实现，与小米科技有限责任公司无任何隶属或授权关系。

## License

[MIT](LICENSE)
