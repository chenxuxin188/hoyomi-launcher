# hoyoMI Launcher

[English](README.md) | **简体中文**

用 Rust 编写的米哈游 / HoYoverse 游戏第三方启动器。原生界面（egui 排版，Direct3D 11 绘制，不使用 WebView），下载基于官方 Sophon 分块协议，目标是跑满带宽并且速度平稳。

> 非官方项目，与米哈游 / HoYoverse 无关联。参考了 [Collapse Launcher](https://github.com/CollapseLauncher/Collapse) 的功能与 Sophon 协议实现。

目前是测试版。各版本的改动见[更新记录](CHANGELOG.zh-CN.md)（0.7.0-beta 之前的版本见英文的 [CHANGELOG.md](CHANGELOG.md)）。

## 下载与安装

从 [Releases](https://github.com/chenxuxin188/hoyomi-launcher/releases) 下载 `hoyomi.exe`（单文件，约 8 MB，不需要运行库），双击即可。

- **第一次运行**会弹出安装窗口，默认装到 `C:\Program Files\hoyoMI Launcher`。装到 Program Files 时会请求管理员权限，之后每次更新启动器也会请求一次：启动器自己的文件夹不对其他程序开放写入。安装游戏只在第一次为 `Games` 文件夹请求一次，之后不再提示。
- **更新**：启动器会自己检查新版本，在“设置 → 关于与更新”里一键更新。也可以直接运行新下载的 exe，它会覆盖已安装的旧版。连不上 GitHub 时，启动器会先走 Windows 里设置的系统代理，再依次尝试公共的 GitHub 镜像（见 [`update-mirrors.txt`](update-mirrors.txt)）；镜像返回的内容只有和项目签名的更新清单一致才会被采用。镜像方能知道的只是“有人在下载这个启动器”。
- **不想安装**：加 `--portable` 参数就地运行。
- **卸载**：在“设置 → 关于与更新”里，或者在 Windows 的“已安装的应用”（设置 → 应用）里。会删除启动器、快捷方式以及图片和壁纸视频缓存，游戏、设置、备份和日志保留。

## 功能

- **游戏管理**：自动读取 HoYoPlay 的全部游戏（原神、星穹铁道、绝区零、崩坏3 等）；每个游戏在游戏名旁边单独选择区服：国服、国际服、B 服（原神、星穹铁道、绝区零），以及崩坏3 国际服的五个分服（欧美、日、韩、东南亚、繁中）；安装、更新、预下载、校验修复、移动位置、卸载；可以接管其它启动器装好的游戏（“安装游戏”按钮下面的“定位已安装的游戏”）。
- **下载**：更新只下载变化的分块；暂停、断网或关闭启动器后从已完成的分块继续，电脑崩溃或断电之后，或者下载途中硬盘被拔出、网络共享断开之后，会先校验文件；网络不通时会显示原因并持续重试；在“设置 → 下载”里可设置限速（所有下载合计）、连接数和缓冲内存上限（后两项在“高级”里），以及由启动器启动的游戏运行时下载是照常、限速还是暂停。
- **同一游戏的另一个区服**：与已装好的区服相同的文件直接从那里复制并逐个校验，只下载其余部分。在官服之外再装 B 服几乎不用下载。
- **原地转换区服**：原神、星穹铁道和星布谷地也可以不装第二份，直接把已装好的游戏转换成另一个区服：只下载两个区服不同的文件，磁盘上只占一份；被替换的文件留在游戏文件夹里，供转换回去时使用。备份只在该区服当前版本仍有内容完全相同的文件时才会用上，版本更新后用不上的会自动清理。
- **启动游戏**：显示模式（跟随游戏内设置、全屏、窗口化或无边框窗口）、自定义分辨率、附加启动参数，统计游戏时长。
- **游戏内设置**：不进游戏就能改文本语言、语音语言、画质、帧率和音量，增减语音包（点击“应用更改”后才生效；各游戏支持的范围见下方说明）；保存过的设置每次启动游戏前都会重新应用，上次保存可以撤销。
- **主页**：游戏背景（有动态视频的播放视频）、带标题的轮播图、活动 / 公告 / 资讯。
- **托盘提醒**：隐藏到托盘或最小化时，每半小时询问一次版本；已安装的游戏有新版本、预下载开放或启动器有更新时弹出通知，点击通知直接打开对应位置（可在“设置 → 关于与更新”里关闭）。期间结束的任务会带着游戏名通知。托盘图标的提示里每个任务各占一行，右键菜单可以启动已安装的游戏、暂停或继续全部下载。
- **界面**：游戏支持的 15 种文本语言都有：简体中文 / 繁體中文 / English / 日本語 / 한국어 / Français / Deutsch / Español / Português / Русский / ภาษาไทย / Tiếng Việt / Bahasa Indonesia / Türkçe / Italiano，首次打开时跟随 Windows 的显示语言（没有对应语言时用英文）；国际服的内容和链接跟随所选语言；可以选择左侧栏显示哪些游戏；窗口大小可以锁定在 1280×720、1600×900 或 1920×1080（默认锁定 1280×720，不会超出屏幕），也可以放开后自由拖动；关闭窗口后留在托盘继续下载；打开时先显示上次的游戏列表和资讯，没有网络也能启动已安装的游戏。

与 Collapse 相比尚未实现：崩坏3 的缓存更新与区服转换、Discord 状态、插件系统、hdiff 差分补丁（这里用分块级对比代替）。

## 使用说明

- **游戏内设置**保存在游戏自己的注册表项里。启动器第一次修改前会把原值备份到 `%APPDATA%\hoyoMILauncher\backups`，不认识的字段原样保留。游戏运行中不能保存；游戏没运行过时对应选项不会出现。游戏运行时（无论由谁启动）也不能更新、修复、移动或卸载。语言方面，崩坏3 只能改语音语言。绝区零没有这一栏，因为它的画质设置是加密的；启动时的分辨率在“启动选项”里设置。这部分格式参考自 Collapse，还没有在各游戏的真实画质数据上逐项实测。
- **动态背景**需要 Windows 自带的“VP9 视频扩展”“Web 媒体扩展”和能硬件解码 VP9 的显卡，否则显示静态背景图。视频只在主页播放，窗口不在前台时暂停，可在“设置 → 常规”里关闭。
- **安装时选的游戏语言**在游戏第一次运行之后才能写入，从下一次启动起生效。
- **问题反馈和功能建议**请提到 [issues](https://github.com/chenxuxin188/hoyomi-launcher/issues/new/choose)，两者各有一张表单。

## 性能

以下都是在一台测试机上的实测（Ryzen 7 9850X3D、Radeon RX 9070 XT、官方 CDN），你的结果取决于带宽、磁盘和显卡。

**下载**：所有文件的分块进同一个队列，下载与解压写盘互不阻塞，连接分散到多个 CDN 节点，并发数随吞吐自动调整，慢连接会被放弃重排。

| 场景 | 结果 |
| --- | --- |
| 原神 国际服，固定 64 连接，20 秒 | 平均 207 MB/s，波动 4.1% |
| 崩坏3 国际服完整安装 34.17 GB | 196 秒，全量校验 0 错误 |

**内存**：用 Direct3D 11 绘制（同一台机器上 OpenGL 光是创建就要约 100 MB），只在有变化时重绘，留在托盘时连窗口和图形设备一起销毁。

| 状态 | 内存 | 显存 | CPU（单核） |
| --- | --- | --- | --- |
| 主页，静态背景 | 约 30 MB | 约 40 MB | 0% |
| 主页，播放动态背景 | 约 60 MB | 约 150 MB | 约 2% |
| 留在托盘（无下载） | 1–2 MB | 0 | 0% |

下载时另外占用的内存由“下载缓冲内存上限”控制，默认 256 MB。

## 命令行

同一个 exe 也能无界面运行。`biz` 是游戏代号，例如 `hk4e_global`、`hkrpg_cn`、`nap_global`、`bh3_global`。

```powershell
hoyomi install hk4e_global --dir "D:\Games\Genshin Impact game" --lang zh-cn
hoyomi update  hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi repair  hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi preload hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi uninstall --dir "D:\Games\Genshin Impact game"
hoyomi bench   hk4e_global --dir "D:\bench" --secs 30
hoyomi install hk4e_cn --region bilibili --dir "D:\Games\Genshin Impact Bilibili"
hoyomi servers
hoyomi gamecfg hkrpg_cn --set FPS=120
hoyomi self-update --check
```

`hoyomi help` 列出全部命令及其选项；输入不认识的命令会报错（退出码 2），不再打开窗口。`hoyomi servers` 列出每个游戏的全部区服以及游戏在各区服的 id。任务的选项：`--region global|cn|bilibili`（默认按 `biz` 的后缀）、`--reuse <目录>`（仅 `install`：从本启动器装在该目录的另一个区服复制相同的文件）、`--server <id>`（同一区域下有多个分服时指定其中一个）、`--conns N`。发布版是窗口程序，在 PowerShell 里要看到输出请用 `cmd /c "hoyomi ..."`。

## 数据位置

- **启动器**：安装时选择的目录，默认 `C:\Program Files\hoyoMI Launcher`。
- **游戏**：默认在启动器目录下的 `Games\游戏\区服`，可在“设置 → 存储”里更改。
- **设置、图片缓存、备份、日志**（`logs\launcher.log`，记录启动器最近做过的操作，设置 → 关于与更新 里可以打开所在文件夹）：`%APPDATA%\hoyoMILauncher`，可用环境变量 `HOYOMI_DATA_DIR` 改到别处。设置了这个变量时，启动器不会把自己加进 Windows 的“已安装的应用”（卸载请到“设置 → 关于与更新”），`hoyomi self-install` 也不会创建快捷方式：桌面和开始菜单各只有一个，创建了就会顶替未设置该变量时安装的启动器的快捷方式。安装窗口仍按勾选的选项创建快捷方式。
- **安装状态和续传日志**：每个游戏目录下的 `.hoyomi`。

## 构建

需要 Rust 1.100 或更新版本和 MSVC 生成工具（Visual Studio Build Tools 的“使用 C++ 的桌面开发”）。

```powershell
cargo build --release
```

产物在 `target\release\hoyomi.exe`。正式发布用的是 `cargo build --profile dist`（产物在 `target\dist\hoyomi.exe`）：体积小一成、启动更快，但链接慢三倍。项目路径很长时链接可能失败，把环境变量 `CARGO_TARGET_DIR` 指到一个短路径即可。`.cargo/config.toml` 让 C 运行库静态链接进 exe，因此没装 Visual C++ 运行库的电脑也能运行；环境变量 `RUSTFLAGS` 会顶掉这个设置，构建时不要设置它。

各模块的说明写在 `src` 下每个文件开头的注释里。着色器是预编译的，改了 `assets/shaders/ui.hlsl` 后按该文件开头的说明重新生成。

## 分支与发布

`develop` 是开发分支，`main` 是发布分支，每个发布对应一个 `v版本号` 标签。版本号的写法和递增规则见 [VERSIONING.md](VERSIONING.md)：测试阶段是 `0.MINOR.PATCH-beta`，只有修复的版本 `PATCH` 加一，有新增或改动的版本 `MINOR` 加一。

1. 在 `develop` 上把 `Cargo.toml` 的 `version` 改成新版本号，把 `CHANGELOG.md` 和 `CHANGELOG.zh-CN.md` 里 “Unreleased” 的内容归到这个版本下，提交。版本号不符合规则或 CHANGELOG 里没有对应小节时，测试会失败。
2. 合并到 `main`，打标签并推送，例如 `git tag v0.7.0-beta`，`git push origin main v0.7.0-beta`。
3. GitHub Actions 会核对标签与版本号、确认标签所在的提交在 `main` 上，然后构建并创建 Release，Release 的说明就是两份 CHANGELOG 里这个版本的小节（先英文后中文）；版本号带 `-` 的标记为预发布。随后它会给更新清单签名并发布到 `update` 分支，启动器通过镜像读取的就是这份清单。

更新清单的签名密钥用 `hoyomi new-update-key --key <文件>` 生成一次：私钥放进仓库的 secret `UPDATE_SIGNING_KEY`（并另存一份妥善保管），公钥是仓库里的 `update-key.pub`。没有配置这个 secret 时照常发布但不生成清单（运行结束时会给出警告），启动器只能通过 GitHub 自己的发布列表发现新版本。发布流程中途失败后可以在 Actions 页面重新运行：已发布的保留，缺少的补上。

测试版会收到更新的测试版和正式版，正式版只收到正式版。
