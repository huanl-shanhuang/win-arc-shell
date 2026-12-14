# Win Arc Shell

Windows 11 桌面外壳与任务栏增强实验项目：把左下角任务栏改造成**扇形同心圆 Dock**，并集成搜索、控制中心、窗口舞台、托盘增强、触摸板手势和看门狗自恢复等能力。

> 状态：**v0.1.0 实验版**。适合代码学习、UI 原型验证和个人桌面改造；尚未完成完整自动化测试与多机型兼容验证。

## 截图

下图来自可交互 Web 原型，用于展示布局、密度和深浅色主题；原生 Win32 版本的实际磨砂、图标和动画效果以实机运行为准。

### 深色 · 24 个主应用 + 6 个后台应用

![Arc Dock 深色布局](docs/screenshots/arc-dock-dark.png)

### 浅色 · 14 个主应用 + 4 个后台应用

![Arc Dock 浅色布局](docs/screenshots/arc-dock-light.png)

### 紧凑布局 · 8 个主应用

![Arc Dock 紧凑布局](docs/screenshots/arc-dock-compact.png)

## 功能概览

- **扇形同心圆 Dock**：以屏幕左下角为圆心，按黄金比例分层；支持主轨道、后台应用环、运行状态点、悬浮放大、标签和弹簧入场动画。
- **原生搜索栏**：支持应用、设置项、文件路径、URL 和网页搜索等入口。
- **控制中心**：聚合 Wi-Fi、蓝牙、飞行模式、音量、电源等系统控制。
- **窗口舞台管理**：提供窗口排列、舞台切换和桌面管理相关能力。
- **托盘栏增强**：重构系统托盘区域的展示与交互。
- **触摸板手势**：支持触摸板设备探测和手势处理。
- **高刷新率动画循环**：使用高精度定时器和自适应帧节奏，减少高刷屏上的动画卡顿。
- **看门狗与开机自启**：支持 supervisor 进程、开机自启注册/注销和停止恢复。

设计参数、坐标换算、弹簧模型、颜色令牌和 Windows 落地要点见 [扇形任务栏设计规范.md](扇形任务栏设计规范.md)。

## 快速开始

### 1. 运行预编译版本

仓库当前附带一个 2026-12-14 构建的预览二进制：

```powershell
cd native-shell
.\win_native_shell.exe
```

如果系统中已经运行过该程序，重复启动会通过互斥量避免多实例。

### 2. 从源码构建

推荐使用 **Rust MSVC 工具链 + Visual Studio Build Tools**：

```powershell
rustup target add x86_64-pc-windows-msvc
cd native-shell
cargo build --release
```

构建产物位于：

```text
native-shell\target\release\win_native_shell.exe
```

> 已知问题：在包含中文的路径下使用 GNU 工具链时，链接器可能因路径编码问题无法创建输出文件。建议改用 MSVC 工具链，或将仓库放到纯英文路径。

### 3. 停止并恢复原生任务栏

```powershell
.\win_native_shell.exe --stop
.\win_native_shell.exe --restore-native-shell
```

### 4. 开机自启

```powershell
# 注册开机自启
.\win_native_shell.exe --install-autostart

# 注销开机自启
.\win_native_shell.exe --uninstall-autostart
```

### 5. 打开 Web 原型

直接用 Edge 或 Chrome 打开：

```text
prototype\index.html
```

也可以通过 URL 参数固定展开并调整应用数量：

```text
prototype\index.html?open=1&n=24&run=6&bg=6&theme=dark&clean=1
```

支持参数：

| 参数 | 说明 |
|---|---|
| `open=1` | 固定展开 Dock |
| `n` | 主轨道应用数量，1–40 |
| `run` | 其中运行中的应用数量 |
| `bg` | 后台应用数量 |
| `theme` | `dark` / `light` / `auto` |
| `clean=1` | 隐藏调试面板和提示文字，适合截图 |

## 项目结构

```text
装修电脑/
├── README.md
├── LICENSE
├── CHANGELOG.md
├── 扇形任务栏设计规范.md
├── docs/
│   ├── architecture.md
│   ├── demo-script.md
│   └── screenshots/
├── prototype/
│   └── index.html          # 可交互 HTML/CSS/JS 高保真原型
└── native-shell/
    ├── Cargo.toml
    ├── Cargo.lock
    ├── win_native_shell.exe
    └── src/
        ├── main.rs             # 入口、命令行参数、高精度帧循环
        ├── arc_dock.rs         # 扇形 Dock 与控制中心界面
        ├── taskbar.rs          # 任务栏、应用枚举、Shell 钩子和主题
        ├── search_bar.rs       # 搜索栏 UI
        ├── search_engine.rs    # 应用/设置/文件/网页搜索
        ├── stage_manager.rs    # 窗口舞台与布局管理
        ├── tray_bar.rs         # 托盘栏
        ├── system_controls.rs # Wi-Fi、音频、电源等系统控制
        ├── touchpad.rs         # 触摸板设备与手势
        ├── gesture_hook.rs     # 全局输入钩子
        ├── autostart.rs        # 开机自启
        └── watchdog.rs         # 看门狗与进程监管
```

更详细的模块说明见 [docs/architecture.md](docs/architecture.md)。

## 安全提示

这是一个会与 Windows 任务栏、窗口、输入事件、系统托盘和开机启动项交互的桌面外壳实验项目。运行前建议：

1. 先保存当前工作，避免窗口管理或任务栏状态异常。
2. 优先在虚拟机、备用账户或非主力工作环境中测试。
3. 如出现任务栏无响应，可使用 `--stop` / `--restore-native-shell`，或在任务管理器中重启 `explorer.exe`。
4. 不要在未审查代码的情况下授予管理员权限或长期开启开机自启。

## 路线图

- 图标右键径向菜单：跳转列表、固定、关闭等。
- 拖拽排序、跨层移动和文件夹分组。
- Dock 式相邻图标放大与窗口缩略图预览。
- 通知角标、时钟/托盘信息整合。
- 更完整的自动化测试、崩溃日志和版本发布流程。

## 演示视频

当前仓库没有直接上传原始屏幕录像：录像中包含个人桌面、浏览器标签、已安装应用和系统状态。建议按 [docs/demo-script.md](docs/demo-script.md) 重新录制干净版本，或使用 `prototype/index.html` 生成无个人信息的演示素材。

## 许可证

本项目采用 [PolyForm Noncommercial License 1.0.0](https://polyformproject.org/licenses/noncommercial/1.0.0/)。

允许个人学习、研究、教学、非商业项目，以及克隆、Fork、修改和分发本项目，但必须保留原始版权声明和许可证。

未经作者书面授权，不得将本项目或其衍生作品用于任何商业用途，包括但不限于商业产品、付费软件、SaaS/云服务、付费支持、咨询培训、广告变现或其他营利性场景。

如需商业授权，请通过 [GitHub Issues](https://github.com/huanl-shanhuang/win-arc-shell/issues) 联系作者。

> 严格来说，该许可证属于“源码可见（source-available）”许可，而不是允许任意商用的 OSI 开源许可证；但仓库仍可公开访问、克隆、Fork 和 Star。
