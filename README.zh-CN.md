<h1 align="center"><img src="docs/banner.svg" alt="pad-haptics" width="100%"></h1>

<p align="center">在 Linux 上把游戏声音变成手柄震动。</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-0b76b8" alt="License: MIT"></a>
  <a href="#快速开始"><img src="https://img.shields.io/badge/platform-Linux-3d6f86" alt="Platform: Linux"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/language-Rust-c2562d" alt="Written in Rust"></a>
  <a href="https://github.com/rexllz/pad-haptics/actions/workflows/checks.yml"><img src="https://img.shields.io/github/actions/workflow/status/rexllz/pad-haptics/checks.yml?branch=main&amp;label=checks" alt="Automated checks"></a>
</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#快速开始">上手</a> ·
  <a href="docs/controllers.md">支持列表</a> ·
  <a href="https://rexllz.github.io/pad-haptics/">演示</a>
</p>

## pad-haptics 是什么？

在 Linux 上查看手柄支持哪些马达，逐个测试震动。遇到没有震动反馈的游戏，还可以把电脑播放的声音转换成手柄震动。

## 快速开始

需要 Linux、Cargo 和 Rust 1.88 或更高版本。跟随声音震动还需要 PipeWire 和 `pw-record`。以下检查无需 root 权限。

```sh
cargo install --locked --git https://github.com/rexllz/pad-haptics pad-haptics
pad-haptics probe
```

`probe` 会列出已连接的手柄和可用通道，不启动马达。如果看到 `no game controller found`，请先唤醒或连接手柄，再试一次。

如果内核驱动支持震动，播放一段音频并运行 `pad-haptics listen --kernel --max 30`。手柄会跟随**电脑上的所有播放声音**震动，强度上限为 30%。认出音乐后不再跟着音乐震，你按键引发的声音震得最明显。按 **Ctrl+C** 停止。用 Cargo 安装的版本可用 `cargo uninstall pad-haptics` 卸载。

- **在 Steam 中使用**时，给没有震动的游戏设置启动选项 `pad-haptics listen -- %command%`。
- **逐个测试马达**可以运行 [`pad-haptics ui`](docs/guide.md#the-motor-test-page)，打开本机测试页。
- **使用额外的马达**前，请先查看[硬件验证情况](#现状)和[可选 udev 规则的权限范围](docs/guide.md#what-the-rule-does)。

这是非官方项目，与手柄厂商无关，不包含厂商的代码或文件。

## 现状

| 功能 | 支持情况 |
|---|---|
| 发现手柄、内核的两路震动 | 支持 |
| 跟着声音震动（`listen`） | 支持，走内核的两路震动 |
| 跟着声音震动时排除音乐 | 支持会重复的音乐，[最多需要几分钟识别](docs/guide.md#a-game-that-has-no-vibration) |
| 扳机里的马达（厂商私有通道） | 支持带四马达通道的手柄 |
| 握把和扳机里的线圈、虚拟手柄 `stand-in` | 实验性 |

[支持列表](docs/controllers.md)写明了手柄类型、连接方式和已知限制。使用私有通道时，按[安装说明](docs/guide.md#install)安装 udev 规则和辅助程序。脚本安装的版本用 `./install.sh --uninstall` 卸载。

## 不弄坏手柄的规则

- 不碰固件、工厂模式、配对和校准，也不写任何会保存的设置。
- 只发有出处并且弄懂了的指令，从不扫描或猜测指令编号。
- 没有“发送任意字节”的入口。
- 正常退出、按 Ctrl+C 或遇到错误时会停止马达。意外中断后可运行 `pad-haptics rest`。

[参与开发](CONTRIBUTING.md) · [安全说明](SECURITY.md)

## 许可证

[MIT](LICENSE)。

Copyright (c) 2026 rexllz。重新分发代码时请保留许可声明。
如果你基于它开发，请注明出处并附上链接：

```md
Based on [pad-haptics](https://github.com/rexllz/pad-haptics) by rexllz
```
