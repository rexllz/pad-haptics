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
  <a href="https://rexllz.github.io/pad-haptics/zh.html">演示</a>
</p>

## pad-haptics 是什么？

在 Linux 上查看手柄支持哪些马达，逐个测试震动。遇到没有震动反馈的游戏，还可以把电脑播放的声音转换成手柄震动。

## 快速开始

需要 Linux、Cargo 和 Rust 1.89 或更高版本。跟随声音震动还需要 PipeWire 和 `pw-record`。以下检查无需 root 权限。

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
| 持续的音效（着火、下雨、引擎） | 支持明显是噪声的声音，震动轻而持续 |
| 告警、警报、计时器的滴滴声 | 支持，从均匀的第四声开始 |
| 用本地模型识别声音种类 | 实验性，见[下文](#持续的音效和识别声音的模型) |
| 扳机里的马达（厂商私有通道） | 支持带四马达通道的手柄 |
| 握把和扳机里的线圈、虚拟手柄 `stand-in` | 实验性 |

[支持列表](docs/controllers.md)写明了手柄类型、连接方式和已知限制。使用私有通道时，按[安装说明](docs/guide.md#install)安装 udev 规则和辅助程序。加上 `--model` 会同时下载[模型](#持续的音效和识别声音的模型)（22 MB，来自模型发布者，按固定校验和检查）。脚本安装的版本用 `./install.sh --uninstall` 卸载。

## 摸得到的告警

食物快烧焦了、血量不多了、时间快到了：游戏用滴滴声提醒你。这类声音是重复的音调，往往比背景音乐还轻，所以排除音乐的规则会把它一起排除。`listen` 靠“精确”来认出它：同一个音调被开和关，每次一样响、一样长，间隔相同。从第四声开始，每一声都是握把上的一下轻击。

在一段游戏录音里，音乐下面每秒一声的告警从第六秒起每一声都有震动，两分半钟里没有别的声音被误认。十一分钟的音乐和说话里一次误判也没有。[识别方法](docs/guide.md#beeps)。

## 持续的音效和识别声音的模型

着火、下雨、引擎、锅开了这类声音没有低频，也没有突然的起音，只等“咚”或“啪”的规则感觉不到它们。`listen` 改为测量声音的质地：没有突出音高的噪声会变成握把上轻而持续的震动，音乐和人声不会。

只看质地分不清倒水声和镲片。一个小模型可以在你自己的处理器上识别听到的声音。安装一次，之后 `listen` 会自动使用：

```sh
./install.sh --user-only --model   # 22 MB，按固定校验和检查
pad-haptics listen                 # 启动时显示 "kinds of sound: named by the model"
pad-haptics listen --no-kinds      # 这一次不用模型
```

- 大约每秒看一次最近两秒的声音，单核耗时 3.4 毫秒，占用 36 MiB 内存。模型是 CED-Tiny，550 万参数，能分辨 527 种声音。
- 计算部分是手写的 Rust，约 1,250 行，只用标准库，不需要其他软件。处理器支持 AVX-512 或 AVX2 时会自动用上。
- 声音本身不会被保存，也不会发送到任何地方。对识别过的声音，只保存十二个数字。
- 模型认出音效时，不那么像噪声的声音也会放行；没认出音效时通道关闭，音乐和说话从头几秒起就被挡住。
- 模型对一个声音的判断会按这个声音的“形状”（十二个数字）记住。下次同一个声音响起，半秒内就能认出来，也更少去问模型。

在十类音效、音乐和说话的录音上，有模型时倒水声和吸尘器声被放行的时间是原来的两到三倍，音乐、歌声和说话被误放行的时间从 9%–43% 降到 1%–3%；笑声和哭声被放行的次数比没有模型时多。这项功能是实验性的：目前在录音上测量过，还没有针对游戏调校。[使用指南](docs/guide.md#naming-kinds-of-sound)写了每一步：模型改变什么、怎么看它的判断、保存了什么、怎么删除。

## 快、本地、小

`listen` 和游戏一起运行，所以要够快，也不能碍事。

| | 实测 |
|---|---|
| 程序内部，从声音到给马达的指令 | 约 45 毫秒，最多 72 毫秒，用不用模型都一样 |
| 处理器和内存 | 约占一个核心的 3%。内存 11 MiB，用模型时 47 MiB |
| 模型看一次两秒的声音 | 单核 3.4 毫秒，大约每秒一次 |
| 程序本身 | 一个 1.2 MiB 的文件。`probe` 大约一毫秒返回 |
| 外部库 | 只有 `libc` 一个 |
| 测试 | 409 个，都不需要手柄 |

- **本地。** 声音来自系统的声音服务，从不使用麦克风，不保存也不发送。模型在你的处理器上运行：不需要显卡，不需要账号，下载一次之后不需要网络。它在自己的线程上运行，不增加延迟。
- **用 Rust 手写。** 模型的计算是项目自己的代码，不是框架。启动时选择 AVX-512、AVX2 或普通代码；看一次用了 3.41 毫秒，通用的推理库跑同一个模型是 3.38 毫秒。
- **一套信号，适配各种马达。** 声音先变成四个位置（两个握把、两个扳机）各一条波形，这一部分不知道手柄是什么。转子马达得到强度，线圈直接播放波形，只有两个马达的手柄把四个位置合并成两个。只有厂商私有通道是专用的，每种协议是一个独立的小模块，每条指令对应一个带类型的函数。

[结构和测量方法（英文）](docs/design.md#time-and-size)。

## 程序里还有

- `stand-in`：软件里的手柄，属于游戏会精细驱动的那一类。游戏发给它的震动和扳机效果，会在你手柄现有的马达上播放。实验性。[用法（英文）](docs/guide.md#a-virtual-controller)。
- 线圈：手柄里装的是线圈而不是转子马达时，线圈直接播放波形，通过手柄自带的声卡，或者通过它的通道传输。实验性。
- `channel info`、`profile` 和 `watch`：显示固件、电量、设置、摇杆和扳机，用于通道已知的手柄。只读，不写入。
- `rumble` 用命令驱动两个标准马达；`channel verify` 先读取全部信息，再逐个驱动每个马达。
- `listen` 还有针对音乐、按键、蓝牙耳机延迟、强度和不补位置的选项。[全部选项（英文）](docs/guide.md#vibration-from-sound)。

## 不弄坏手柄的规则

- 不碰固件、工厂模式、配对和校准，也不写任何会保存的设置。
- 只发有出处并且弄懂了的指令，从不扫描或猜测指令编号。
- 没有“发送任意字节”的入口。
- 正常退出、按 Ctrl+C 或遇到错误时会停止马达。意外中断后可运行 `pad-haptics rest`。

[参与开发](CONTRIBUTING.md) · [安全说明](SECURITY.md)

## 许可证

[MIT](LICENSE)。

可选的模型是 CED-Tiny，作者 Heinrich Dinkel、Yongqing Wang、Zhiyong Yan、Junbo Zhang、Yujun Wang（“CED: Consistent ensemble distillation for audio tagging”，2024），采用 Apache License 2.0。模型从发布者处下载，不包含在本仓库中。

Copyright (c) 2026 rexllz。重新分发代码时请保留许可声明。
如果你基于它开发，请注明出处并附上链接：

```md
Based on [pad-haptics](https://github.com/rexllz/pad-haptics) by rexllz
```
