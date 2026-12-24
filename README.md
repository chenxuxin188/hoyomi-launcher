# hoyoMI Launcher

用 Rust 编写的米哈游 / HoYoverse 游戏第三方启动器。界面由 egui 排版、用 Direct3D 11 原生绘制（不使用 WebView，也不使用 OpenGL），下载基于官方 Sophon 分块协议，并针对“跑满带宽、速度平稳”重新设计了下载引擎。

> 非官方项目，与米哈游 / HoYoverse 无关联。参考了 [Collapse Launcher](https://github.com/CollapseLauncher/Collapse) 的功能与 Sophon 协议实现。

当前为测试版（版本号见 Releases）。从 [Releases](https://github.com/chenxuxin188/hoyomi-launcher/releases) 下载 `hoyomi.exe`（单文件，约 9 MB，无需安装运行库），双击即可安装。

## 功能

| 功能 | 说明 |
| --- | --- |
| 游戏列表 | 自动读取 HoYoPlay 接口里的全部游戏（原神、星穹铁道、绝区零、崩坏3 等），支持国际服 / 国服切换 |
| 主页 | 游戏背景（有动态视频的游戏播放视频）、Logo 与版本标题、带标题的轮播图、活动 / 公告 / 资讯列表（点击在浏览器打开） |
| 窗口 | 没有系统标题栏和边框：拖动顶栏移动窗口，拖动窗口边缘改变大小，关闭按钮在区服选择的右边 |
| 安装 | 选择安装目录和语音包，显示下载大小、安装后占用和磁盘剩余空间 |
| 更新 | 与已安装版本的清单做分块级对比，只下载变化的分块，原地更新 |
| 预下载 | 新版本开放预下载时提前把变化的分块存到暂存区，正式更新时不再走网络 |
| 校验修复 | 多线程校验全部文件分块的 MD5，只重新下载损坏 / 缺失的部分 |
| 导入已有游戏 | “定位已安装的游戏”后校验并接管其它启动器安装的游戏 |
| 断点续传 | 暂停、取消、关闭启动器或断网后，下次从已完成的分块继续，不重新校验 |
| 启动游戏 | 自定义分辨率、全屏 / 无边框、附加启动参数，统计游戏时长 |
| 语音包管理 | 在游戏设置里增减语音包后一键应用 |
| 移动游戏位置 | 在游戏设置里把已安装的游戏移到别的文件夹：同一磁盘直接改名，跨磁盘先复制并核对大小再删除原文件，可暂停和取消 |
| 卸载 | 只删除本启动器安装的文件 |
| 下载设置 | 最大连接数、自适应并发、限速、缓冲内存上限（对进行中的下载立即生效） |
| 界面语言 | 简体中文 / English / 日本語 / 한국어。国际服的游戏名、Logo 标题图、轮播图、活动 / 公告 / 资讯及其标题都按所选语言获取；点开的 HoYoLAB 和 HoYoverse 活动页也会以该语言打开（国服只有中文内容） |
| 游戏内设置 | 不进游戏就能改文本语言、语音语言、分辨率、全屏、画质、帧率和音量（原神、星穹铁道、崩坏3；崩坏3 只有语音语言，绝区零只支持分辨率和全屏） |
| 游戏语言 | 安装时和语音包一起选文本 / 语音语言；游戏在本机运行过就立刻写入，否则在首次启动后写入，之后的启动生效 |
| 托盘图标 | 关闭窗口后留在托盘继续下载，悬停显示进度和速度，任务完成时通知；左键打开窗口，右键菜单退出。留在托盘时窗口、界面和显卡资源全部释放，只剩后台任务 |
| 安装与自更新 | 首次运行自行安装；之后从 GitHub Releases 检查新版本，下载、校验 SHA-256 后替换自身并重启 |

### 安装、再次打开与更新

`hoyomi.exe` 自己就是安装程序：

- **没装过**：弹出安装窗口，选择目录（默认 `C:\Program Files\hoyoMI Launcher`），可选桌面 / 开始菜单快捷方式。装到 Program Files 会请求一次管理员权限，用来创建目录并给当前用户写入权限，之后更新启动器和安装游戏都不再提示。
- **已经装过，再次打开下载的 exe**：版本相同或更旧时直接启动已安装的那一份；版本更新时先让正在运行的旧版退出，在原位置覆盖安装，然后启动。
- **只能运行一个**：启动器已在运行（包括隐藏在托盘）时再次打开，会把已有窗口调到前台。
- 不想安装可以加 `--portable` 参数就地运行。卸载在“设置 → 关于”里，只删除启动器和快捷方式，游戏和设置保留。

### 动态背景与轮播图标题

- **动态背景**：官方的背景视频是 VP9 / WebM，由 Windows 自带的 Media Foundation 交给显卡解码，画面从解码到显示始终留在显卡上，启动器不自带解码器，也不使用 WebView。需要系统里有“VP9 视频扩展”和“Web 媒体扩展”（Windows 10 / 11 默认自带），以及能硬件解码 VP9 的显卡；缺少其中任何一样时保持静态背景图（不会改用 CPU 解码）。视频只在主页播放；窗口不在前台时暂停，游戏运行、最小化或隐藏到托盘时停止并释放内存；可在“设置 → 行为”里关闭。视频不播放声音。
- **轮播图标题**：官方接口只给轮播图的图片和链接，标题取自链接指向的页面（米游社 / HoYoLAB 文章的标题、YouTube 视频名、活动页的网页标题），查到后缓存在本地；查不到标题的轮播图不显示标题条。

### 游戏内设置说明

这些设置由游戏保存在注册表 `HKCU\Software\miHoYo\…`（国际服星穹铁道在 `Cognosphere`）下。启动器只修改游戏已经写过的值（唯一的例外：星穹铁道和崩坏3 还没保存过自己的分辨率文档时，改分辨率会按游戏自己的格式写入一份，否则游戏会忽略这次修改），不认识的字段原样保留，并在第一次修改前把原始值备份到 `%APPDATA%\hoyoMILauncher\backups`。游戏没运行过或没保存过某类设置时，对应选项不会出现。游戏运行中不能保存（游戏退出时会把自己的设置写回去）。

格式参考自 Collapse；目前只在按该格式构造的数据和本机真实的星穹铁道显示设置上验证过，还没有在各游戏的真实画质数据上逐项实测。绝区零的画质设置保存在加密文件里，无法编辑。

### 与 Collapse 相比尚未实现

崩坏3 的缓存更新与区服转换、Discord 状态、插件系统、hdiff 差分补丁更新（这里用分块级对比代替，效果相近但个别版本下载量可能略大）。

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

本机实测（Ryzen 7 9850X3D、Radeon RX 9070 XT、1280×730 的窗口；“内存”是任务管理器显示的专用工作集）：

| 状态 | 内存 | 提交内存 | 显存 | CPU（单核占比） | 显卡 |
| --- | --- | --- | --- | --- | --- |
| 主页，静态背景 | 约 30 MB | 约 70 MB | 约 40 MB | 0% | 0% |
| 主页，播放动态背景 | 约 60 MB | 约 170 MB | 约 150 MB | 约 2% | 视频解码单元约 10%，3D 不到 1% |
| 动态背景，窗口不在前台 | 约 60 MB | 约 170 MB | 约 150 MB | 0% | 0% |
| 最小化 | 1–3 MB | 60–120 MB | 30–75 MB | 0% | 0% |
| 留在托盘（无下载） | 1–2 MB | 约 10 MB | 0 | 0% | 0% |

下载时额外占用受“下载缓冲内存上限”控制（默认 256 MB），与界面无关。

这些数字是这样来的：

- **用 Direct3D 11 绘制**。同一台机器上，一个 OpenGL 上下文在创建时就要占掉约 100 MB（都在显卡驱动里），Vulkan 和 Direct3D 12 更多，而 Direct3D 11 的设备只要约 20 MB。所以界面由 egui 排版，绘制是自己写的一个很小的 Direct3D 11 渲染器（[src/gfx.rs](src/gfx.rs)）。没有可用显卡时使用 Windows 自带的软件渲染。
- **留在托盘时没有窗口**。关闭到托盘会销毁窗口、图形设备、字体图集和所有贴图，并把不再使用的内存交还系统；点托盘图标时再重新创建，窗口回到原来的位置。
- **只在有变化时重绘**。界面空闲时不产生任何 CPU 和显卡占用。
- **视频帧不离开显卡**。显卡解码出的画面在显卡上直接拷进背景贴图；播放时每帧只重画上一次排好的界面，不重新排版。窗口不在前台时不解码。
- 背景图按窗口实际像素解码，切换游戏时释放上一个游戏的贴图，字体用内存映射加载，最小化时把内存交还系统。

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

启动器自身和游戏内设置也有对应命令：

```powershell
hoyomi version
hoyomi self-install "D:\Apps\hoyoMI Launcher"     # 不弹窗安装，加 --no-shortcuts 不建快捷方式
hoyomi self-update --check                        # 只检查；去掉 --check 则下载并替换
hoyomi self-uninstall                             # 需用已安装的那一份运行
hoyomi gamecfg hkrpg_cn                           # 列出游戏内设置
hoyomi gamecfg hkrpg_cn --set FPS=120 --set EnableVSync=false
hoyomi gamecfg hk4e_global --text-lang zh-cn --voice-lang ja-jp
```

通用选项：`--region global|cn`、`--conns N`。`bench` 用真实游戏数据限时下载并输出每秒速度和波动统计，还支持 `--no-adaptive`、`--limit-mb N`、`--verify`。在 PowerShell 里要看到输出请用 `cmd /c "hoyomi ..."` 或接管道（发布版是窗口程序）。

## 数据位置

- 启动器本体：安装时选择的目录，默认 `C:\Program Files\hoyoMI Launcher`；安装位置记录在 `%APPDATA%\hoyoMILauncher\install.json`
- 游戏默认安装目录：启动器安装目录下的 `Games`（默认即 `C:\Program Files\hoyoMI Launcher\Games`），可在设置里更改。每个游戏装在其下的 `游戏\区服` 子目录，例如 `Genshin Impact\Global`。目录不可写时（如 Program Files），首次安装会弹一次管理员权限确认，用来创建目录并给当前用户写入权限，之后不再提示
- 启动器设置、图片缓存、游戏内设置的备份：`%APPDATA%\hoyoMILauncher`（可用环境变量 `HOYOMI_DATA_DIR` 改到别处）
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
| `src/shell.rs` | 窗口与事件循环：按需重绘、留在托盘时销毁窗口并在需要时重建 |
| `src/gfx.rs`、`assets/shaders/` | Direct3D 11 渲染器和它的着色器（`.cso` 是用 Windows SDK 的 fxc 预编译好的，改了 `ui.hlsl` 后按文件开头的说明重新生成） |
| `src/textures.rs` | 远程图片的磁盘缓存与贴图管理 |
| `src/video.rs` | 动态背景：Media Foundation 在显卡上解码，按时间把帧拷进背景贴图 |
| `src/titles.rs` | 轮播图标题的查询与缓存，链接的语言参数 |
| `src/i18n.rs` | 日语、韩语界面文字表（中文和英文写在各处调用的地方），以及检查有无漏译的测试 |
| `src/bench.rs` | 命令行模式 |
| `src/gamecfg.rs`、`src/reg.rs` | 游戏内设置的读取与修改（注册表） |
| `src/tray.rs` | 托盘图标 |
| `src/instance.rs` | 单实例与唤起已运行的窗口 |
| `src/setup.rs`、`src/installer.rs` | 启动器自身的安装、覆盖更新、卸载，以及安装窗口 |
| `src/update.rs`、`src/version.rs` | 自更新与版本号比较 |
| `src/access.rs` | 安装目录的写入权限（一次性提权） |

## 分支与发布

- `main`：发布分支，只接收从 `develop` 合并过来的、准备发布的提交；每个发布对应一个 `v版本号` 标签。
- `develop`：开发分支，日常提交都在这里。

发布一个版本：

1. 在 `develop` 上把 `Cargo.toml` 的 `version` 改成新版本号（测试版形如 `0.1.0-beta.2`，正式版形如 `0.1.0`），提交。
2. 合并到 `main`，打标签并推送：`git tag v0.1.0-beta.2`，`git push origin main v0.1.0-beta.2`。
3. GitHub Actions（`.github/workflows/release.yml`）会核对标签与版本号、构建并创建 Release，把 `hoyomi.exe` 作为附件上传；版本号带 `-` 的标记为预发布。

启动器按语义化版本比较：测试版会收到更新的测试版和正式版，正式版只收到正式版。
