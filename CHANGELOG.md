# Changelog

All notable changes to this project are documented in this file.

## Unreleased

### Changed

- 许可证由 MIT 调整为 PolyForm Noncommercial License 1.0.0：允许非商业学习、克隆、Fork、修改和分发，商业使用需另行授权。
- 从 Git 跟踪中移除预编译 `win_native_shell.exe`，构建产物改为本地忽略；后续可作为 GitHub Release 附件发布。

## 0.1.0 - 2026-12-14

### Added

- 扇形同心圆 Dock 的 Web 高保真原型与布局算法。
- 深色、浅色和紧凑布局截图。
- Rust 原生 Shell 实验模块：
  - Arc Dock 与控制中心；
  - 应用/设置/文件/网页搜索；
  - 窗口舞台管理；
  - 托盘栏；
  - 系统控制；
  - 触摸板手势；
  - 开机自启与看门狗。
- 命令行停止、恢复、自启注册和触摸板探测参数。
- README、MIT License、架构说明和演示录制脚本。

### Known limitations

- 原生模块尚未建立完整自动化测试。
- 不同 Windows 版本、DPI、多显示器和输入法环境仍需兼容验证。
- 原始演示录像包含个人桌面信息，未直接纳入仓库。
