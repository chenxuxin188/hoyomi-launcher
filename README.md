# hoyoMI Launcher

用 Rust 编写的米哈游 / HoYoverse 游戏第三方启动器。界面用 egui 原生渲染（不使用 WebView），下载基于官方 Sophon 分块协议，并针对“跑满带宽、速度平稳”重新设计了下载引擎。

> 非官方项目，与米哈游 / HoYoverse 无关联。参考了 [Collapse Launcher](https://github.com/CollapseLauncher/Collapse) 的功能与 Sophon 协议实现。

可执行文件：`dist/hoyomi.exe`（单文件，约 8 MB，无需安装运行库）。

## 功能

| 功能 | 说明 |
| --- | --- |
| 游戏列表 | 自动读取 HoYoPlay 接口里的全部游戏（原神、星穹铁道、绝区零、崩坏3 等），支持国际服 / 国服切换 |
| 主页 | 游戏背景图、Logo、轮播图、活动 / 公告 / 资讯列表（点击在浏览器打开） |
| 安装 | 选择安装目录和语音包，显示下载大小、安装后占用和磁盘剩余空间 |
| 更新 | 与已安装版本的清单做分块级对比，只下载变化的分块，原地更新 |
| 预下载 | 新版本开放预下载时提前把变化的分块存到暂存区，正式更新时不再走网络 |
| 校验修复 | 多线程校验全部文件分块的 MD5，只重新下载损坏 / 缺失的部分 |
| 导入已有游戏 | “定位已安装的游戏”后校验并接管其它启动器安装的游戏 |
| 断点续传 | 暂停、取消、关闭启动器或断网后，下次从已完成的分块继续，不重新校验 |
| 启动游戏 | 自定义分辨率、全屏 / 无边框、附加启动参数，统计游戏时长 |
| 语音包管理 | 在游戏设置里增减语音包后一键应用 |
| 卸载 | 只删除本启动器安装的文件 |
| 下载设置 | 最大连接数、自适应并发、限速、缓冲内存上限（对进行中的下载立即生效） |
| 界面语言 | 简体中文 / English |

### 与 Collapse 相比尚未实现

Collapse 的以下功能这一版没有做：各游戏专属的画质 / 帧率设置编辑（注册表）、崩坏3 的缓存更新与区服转换、Discord 状态、插件系统、启动器自更新、托盘图标、视频动态背景、hdiff 差分补丁更新（这里用分块级对比代替，效果相近但个别版本下载量可能略大）。

## 下载引擎为什么更快更稳

Sophon 把一个游戏拆成十几万个约 1 MB 的分块。速度跑不满、忽高忽低，通常是因为按文件逐个处理、下载和解压写盘互相阻塞、或者被单个慢连接拖住。这里的做法：

1. **全局分块队列**：所有文件的分块进同一个队列，并发数不会在文件边界掉下来。
2. **网络 / CPU / 磁盘解耦**：异步任务只负责把分块下载到内存；独立线程池做 zstd 解压、MD5 校验和定位写盘；用内存预算做背压，磁盘慢时也不会抖动。
3. **多 CDN 节点 + 长连接**：解析出 CDN 域名的全部地址，把 HTTP/1.1 长连接分散到各个节点上，单个节点变慢不影响整体。
4. **自适应并发**：从 32 个连接起步，只要吞吐还在涨就继续加，涨不动就停在那里，定期再试探。
5. **慢连接淘汰**：某个请求明显慢于平均水平或卡住时立刻放弃并重新排队。
6. **先校验后落盘 + 日志**：每个分块在内存里校验通过才写入，写完记入日志，所以续传不需要重新扫描文件。

### 实测（本机，官方 CDN，2026-12-23）

| 场景 | 结果 |
| --- | --- |
| 原神 国际服，固定 64 连接，20 秒 | 平均 207 MB/s，最低 191，最高 218，波动 4.1% |
| 原神 国际服，自适应，30 秒 | 平均 177 MB/s，波动 8.7% |
| 崩坏3 国际服完整安装 34.17 GB | 196 秒完成，全程 140–190 MB/s，之后全量哈希校验 0 错误 |
| 崩坏3 预下载 9.2.0（17 GB）后更新 | 更新阶段 0 网络流量，11 秒写完 18.56 GB，校验 0 错误 |

能否“跑满”取决于你的带宽、磁盘和 CDN 节点；以上数字只代表这台测试机。

## 内存占用

本机实测空闲时工作集约 130–190 MB（提交内存约 235–315 MB，其中大部分是显卡驱动的 OpenGL 上下文）。下载时额外占用受“下载缓冲内存上限”控制（默认 256 MB）。背景图按窗口实际像素解码，切换游戏时释放上一个游戏的贴图，中文字体用内存映射加载。

## 构建

需要 Rust（stable）和 MSVC 生成工具（Visual Studio Build Tools 的“使用 C++ 的桌面开发”）。

```powershell
cargo build --release
```

产物在 `target\release\hoyomi.exe`。如果项目所在路径很长，链接可能因 Windows 路径长度限制失败，可把输出目录指到短路径：

```powershell
$env:CARGO_TARGET_DIR = "C:\hoyomi-target"; cargo build --release
```

## 命令行

同一个 exe 也能无界面运行（`biz` 例如 `hk4e_global`、`hkrpg_cn`、`nap_global`、`bh3_global`）：

```powershell
hoyomi install hk4e_global --dir "D:\Games\Genshin Impact game" --lang zh-cn
hoyomi update  hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi repair  hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi preload hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi bench   hk4e_global --dir "D:\bench" --secs 30
```

通用选项：`--region global|cn`、`--conns N`。`bench` 用真实游戏数据限时下载并输出每秒速度和波动统计，还支持 `--no-adaptive`、`--limit-mb N`、`--verify`。在 PowerShell 里要看到输出请用 `cmd /c "hoyomi ..."` 或接管道（发布版是窗口程序）。

## 数据位置

- 游戏默认安装目录：`C:\Program Files\hoyoMI Launcher\Games`，可在设置里更改。每个游戏装在其下的 `游戏\区服` 子目录，例如 `Genshin Impact\Global`。目录不可写时（如 Program Files），首次安装会弹一次管理员权限确认，用来创建目录并给当前用户写入权限，之后不再提示
- 启动器设置与图片缓存：`%APPDATA%\hoyoMILauncher`（可用环境变量 `HOYOMI_DATA_DIR` 改到别处）
- 每个游戏目录下的 `.hoyomi`：安装状态、已安装版本的清单、续传日志、预下载暂存区

## 代码结构

| 文件 | 内容 |
| --- | --- |
| `src/api.rs` | HoYoPlay 启动器接口与 Sophon getBuild 接口 |
| `src/sophon/proto.rs` | Sophon 清单 protobuf（手写 prost 定义，不需要 protoc） |
| `src/sophon/plan.rs` | 由清单生成下载计划：快速对比 / 哈希校验 / 预下载三种模式 |
| `src/sophon/engine.rs` | 下载引擎 |
| `src/task.rs` | 安装 / 更新 / 修复 / 预下载 / 卸载流程与安装状态 |
| `src/launch.rs` | 启动游戏、启动参数 |
| `src/app.rs` | 界面与后台共享的状态和操作 |
| `src/ui.rs` | egui 界面 |
| `src/textures.rs` | 远程图片的磁盘缓存与贴图管理 |
| `src/bench.rs` | 命令行模式 |
