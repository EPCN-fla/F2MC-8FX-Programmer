<div align="center">

<img src="docs/assets/logo.png" width="96" height="96" alt="F2MC-8FX Programmer Logo" />

# F2MC-8FX Programmer

**一块板子干两件事：开源富士通 F2MC-8FX 单片机编程器 + 标准 STM32 CMSIS-DAP 调试烧录器，全平台 USB 免驱即插即用。**

<p align="center">
  <a href="docs/上位机使用说明.md"><img src="https://img.shields.io/badge/Studio%20%26%20FW-v0.3.0-1F6FEB?style=flat-square" alt="Version" /></a> <a href="diagram/F2MC-LINK_v1.2.pdf"><img src="https://img.shields.io/badge/Hardware-F2MC--LINK%20v1.2-2EA44F?style=flat-square" alt="Hardware" /></a> <a href="docs/通信协议约定.md"><img src="https://img.shields.io/badge/USB-CMSIS--DAP%20v1%2Fv2-007ACC?style=flat-square" alt="CMSIS-DAP" /></a> <a href="hmi/Cargo.toml"><img src="https://img.shields.io/badge/Host-Rust%20%2F%20egui-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust" /></a> <a href="LICENSE"><img src="https://img.shields.io/github/license/EPCN-fla/F2MC-8FX-Programmer?style=flat-square&color=orange" alt="License" /></a> <a href="https://github.com/EPCN-fla/F2MC-8FX-Programmer/stargazers"><img src="https://img.shields.io/github/stars/EPCN-fla/F2MC-8FX-Programmer?style=flat-square" alt="Stars" /></a>
</p>

**简体中文** &nbsp;|&nbsp; [English](README.en.md)

[核心亮点](#features) · [快速上手](#quick-start) · [接线红线](#wiring) · [上位机与命令行](#host-tools) · [工作原理](#architecture) · [文档与编译](#docs)

</div>

---

<a id="features"></a>

## ✨ 这个项目能干什么？

以前烧录富士通 **F2MC-8FX** 老单片机，不是得买昂贵或绝版的官方仿真器，就是得忍受老旧难用的上位机。**F2MC-8FX Programmer（F2MC-LINK）** 把整套硬件原理图、固件和跨平台上位机全部开源出来：

- **🔀 一块板子两用**：既能通过单线 DBG 给 **富士通 F2MC-8FX** 烧录/校验/读回/解锁，本身也是一把标准的 **STM32 CMSIS-DAP（SWD）** 调试烧录器，日常开发不用频繁换线换工具。
- **🔌 全平台插上就用**：同一个 USB 口同时提供 **CMSIS-DAP v1（HID）+ v2（Bulk）** 双接口——Win8.1/10/11 自动认 WinUSB，**老电脑 Win7 走 HID 照样免驱**，Linux 和 macOS 也免驱。
- **🛡️ 烧芯片防变砖兜底**：内置 **216 款 F2MC 型号库**，自动拦截不兼容芯片；擦除前自动备份本片出厂时钟校准（CR Trimming）并在擦后写回；v0.3.0 实时盯着 5V 供电电压，严重欠压会先弹窗问你确认，绝不硬烧。
- **🧰 三种顺手用法**：提供 **F2MC Studio 图形上位机**（`f2mc-studio-gui`）、**命令行 & OpenOCD 兼容桥**（`f2mc-studio-cli`），也能直接配合姊妹项目 **[F2MC-8FX Workbench](https://github.com/EPCN-fla/F2MC-8FX-Workbench)** 在 VS Code 里按 `F8` 一键烧录。

---

<a id="quick-start"></a>

## 🚀 快速上手

从打板到烧进第一颗芯片，只需 4 步：

```mermaid
flowchart LR
    A["1. 打板并刷入固件"] --> B["2. 按表接好 J2 排针"]
    B --> C["3. 打开 F2MC Studio"]
    C --> D["4. 选型号 · 拖入文件 · 一键烧录"]
```

1. **准备编程器硬件与固件**：按 [F2MC-LINK v1.2 原理图](diagram/F2MC-LINK_v1.2.pdf) 打板焊接（主控 STM32F103C8T6），编译 `firmware/` 得到 `F2MC-LINK.hex`，通过板子自带的 SWD 口（PA13/PA14）刷入即可。
2. **编译或下载上位机**：在 `hmi/` 目录运行 `cargo build --release -p f2mc-gui -p f2mc-cli`，生成 `f2mc-studio-gui.exe` 和 `f2mc-studio-cli.exe`（详见 [文档与编译](#docs)）。
3. **烧录 F2MC-8FX**：打开 `f2mc-studio-gui` → 选 **F2MC-8FX** → 连接编程器 → 搜索选中芯片型号 → 把 `.mhx` 或 `.hex` 文件拖进窗口 → 点 **烧录**（36 KB 全片约 25~40 秒）。
4. **烧录 / 调试 STM32**：既可以在 `f2mc-studio-gui` 里切到 **STM32** 模式自动识别芯片一键烧录，也可以直接用 **OpenOCD / probe-rs / pyOCD / STM32CubeIDE / Keil** 选 CMSIS-DAP 调试器使用。

---

<a id="wiring"></a>

## ⚠️ 硬件与接线红线（通电前必看）

> 以 **[F2MC-LINK v1.2 原理图](diagram/F2MC-LINK_v1.2.pdf)** 为准（[v1.1 原理图](diagram/F2MC-LINK_v1.1.pdf) 仅用于维护旧板）。通电前请务必确认以下接线，避免反灌烧板：

| J2 引脚 | 信号定义 | 烧 F2MC-8FX 怎么接 | 烧 STM32（SWD）怎么接 |
| :---: | :--- | :--- | :--- |
| **1** | **受控 5V (`5V_OUT`)** | ✅ 接目标 VCC（由固件自动开关） | ❌ 悬空不接 |
| **2** | **常供 3.3V (`3V3`)** | ❌ **必须悬空不接** | ✅ 接目标 3.3V（若目标自供电可不接） |
| **3** | **DBG / SWDIO** | ✅ 接目标 DBG | ✅ 接目标 SWDIO |
| **4** | **SWCLK** | ❌ **必须悬空不接** | ✅ 接目标 SWCLK |
| **5** | **GND** | ✅ 接目标 GND | ✅ 接目标 GND |

- **只插一根 USB**：板子上的 `J1` 和 `J4` 共用同一路 USB，**只能插其中一个**。
- **烧 F2MC 时目标板必须断电**：千万别让目标板自己通电，也别连着串口模块/调试器从 I/O 往芯片倒灌电，否则会供电冲突或进不了编程模式。
- **只烧允许 5V 编程的芯片**：不兼容 5V 的低压型号或高压复位型号会被上位机自动拦截。
- **两类目标别同时挂**：J2.3 脚由 DBG 和 SWDIO 共用，烧 STM32 前请先拔掉 F2MC 目标板。遇到供电异常或通信卡死，请按 [供电排障与恢复](docs/供电排障与恢复.md) 顺序排查。

---

<a id="host-tools"></a>

## 💻 上位机与命令行（F2MC Studio）

上位机全套使用 Rust 编写（源码在 `hmi/`），按使用习惯任选其一即可：

| 使用形态 | 适合场景 | 核心能力 |
| :--- | :--- | :--- |
| **图形界面**<br/>`f2mc-studio-gui` | 日常研发、产线烧录、查看实时电压 | F2MC / STM32 双模式切换、中英双语、浅/深主题、拖放烧录、顶栏 5V 电压分级监控、完整/精简读回导出、日志过滤导出 |
| **命令行工具**<br/>`f2mc-studio-cli` | 批量脚本、CI 自动烧录、排障恢复 | 原生子命令（`probes` / `program` / `verify` / `erase` / `readout` / `recover`），内置 `--openocd` 兼容桥接模式 |
| **VS Code 插件**<br/>[F2MC-8FX Workbench](https://github.com/EPCN-fla/F2MC-8FX-Workbench) | 边写代码边编译烧录 | 无需另开上位机，直接在 VS Code 中按 `F7` 编译、`F8` 一键烧录、`F9` 整片擦除 |

### 常用命令行速查

```bash
# 查看已连接的编程器通道
f2mc-studio-cli probes

# 烧录（自动识别 Intel HEX 与 Motorola S-record）
f2mc-studio-cli program app.mhx --chip MB95F636H

# 只读校验（绝不擦除，遇加密锁直接停止）
f2mc-studio-cli verify app.mhx --chip MB95F636H

# 按芯片真实 Flash 分段读出备份
f2mc-studio-cli readout backup.hex --chip MB95F636H

# 整片擦除（加密芯片也可借此解锁）
f2mc-studio-cli erase --chip MB95F636H

# 链路恢复（⚠️ 会清空用户程序，慎用）
f2mc-studio-cli recover --chip MB95F636H

# OpenOCD 兼容桥接模式（可直接当作 openocd 被外部工具调用）
f2mc-studio-cli --openocd -f hmi/openocd/f2mc-target.cfg -c "program app.hex verify reset exit"
```

<details>
<summary><b>🛡️ 展开查看 F2MC 防变砖安全流程与 5V 电压分级保护</b></summary>

烧录前上位机会自动按 v0.3.0 安全流程为你兜底，防止把芯片出厂时钟校准擦丢或在欠压下写坏 Flash：

```mermaid
flowchart LR
    A["连接 & 核对固件版本"] --> B["备份本片出厂 CR 校准"]
    B --> C["检测 5V_OUT 电压"]
    C -->|"正常 / 轻微压降 (≥3.8V)"| D["整片擦除一次"]
    C -->|"严重欠压 (3.5~3.8V)"| C1["弹窗请人工确认"]
    C1 -->|"确认继续"| D
    D --> E["恢复并复查 CR 校准"]
    E --> F["分块写入 & 读回校验"]
    F --> G["按需上锁 / 复位运行"]
```

| 编程器输出电压 | 状态分级 | 擦写策略 |
| :---: | :---: | :--- |
| `4.500–5.500 V` | **正常** | 直接放行 |
| `4.200–4.499 V` | **轻微压降** | 直接放行并记录日志 |
| `3.800–4.199 V` | **欠压警告** | 提示检查线束，无需弹窗确认 |
| `3.500–3.799 V` | **严重欠压** | GUI 弹窗确认后**仅放行本次任务**（CLI 不代为确认） |
| `< 3.500 V` / `> 5.500 V` / ADC 故障 | **禁止擦写** | 直接关断供电报错，不可绕过 |

- **镜像自动清洗**：自动剔除 NVR 校准区（`0xFFBB~0xFFBF`）和安全锁字节（`0xFFFC`），避免误改校准或意外上锁；检测到地址冲突或越界会在擦除前直接拦截。
- **不盲目重试**：物理擦除只发一次；遇超时立即停手保护现场，请勿随意拔线，先确认目标不忙再按 [供电排障与恢复](docs/供电排障与恢复.md) 处理。

</details>

---

<a id="architecture"></a>

## 🧭 工作原理一览

整套系统分三层：**电脑端工具**通过 USB 给编程器发指令，**F2MC-LINK 固件（STM32F103）**自动把指令分流——厂商扩展命令 `0x80` 走单线 DBG 烧录富士通芯片，标准 DAP 命令 `0x00~0x7F` 走 SWD 调试烧录 STM32。

```mermaid
flowchart LR
    subgraph PC["电脑端"]
        GUI["f2mc-studio-gui<br/>图形上位机"]
        CLI["f2mc-studio-cli<br/>命令行 / OpenOCD 桥"]
        EXT["F2MC-8FX Workbench<br/>VS Code 插件"]
        OC["OpenOCD / probe-rs / pyOCD"]
    end

    subgraph LINK["F2MC-LINK 编程器 (STM32F103)"]
        USB["CMSIS-DAP v1 (HID) + v2 (Bulk)"]
        V["Vendor 引擎 (0x80)<br/>New8FX 协议 + 5V 监测"]
        S["标准 SWD 引擎 (0x00~0x7F)"]
        USB --> V
        USB --> S
    end

    subgraph MCU["目标单片机"]
        F2MC["富士通 F2MC-8FX<br/>(DBG 单线 UART + 受控 5V)"]
        STM["STM32 全系<br/>(SWDIO + SWCLK)"]
    end

    GUI --> USB
    CLI --> USB
    EXT --> USB
    OC --> USB
    V -->|"62.5k → 500k bps"| F2MC
    S -->|"SWD"| STM
```

---

<a id="docs"></a>

## 📚 文档导航与本地编译

需要深入了解协议、固件细节或排障步骤，直接看对应文档即可：

| 文档 | 内容说明 |
| :--- | :--- |
| [上位机使用说明](docs/上位机使用说明.md) | F2MC Studio GUI 全部功能、CLI 命令、OpenOCD 桥接与 STM32 烧录说明 |
| [固件使用说明](docs/固件使用说明.md) | 硬件电路说明、CubeMX/STM32CubeIDE 构建、New8FX 时序与 SWD 引擎细节 |
| [供电排障与恢复](docs/供电排障与恢复.md) | 欠压排查、消除倒灌电与异常芯片现场恢复步骤 |
| [通信协议约定](docs/通信协议约定.md) | 上位机 ↔ 编程器 L1 帧格式、错误码、电压分级授权与会话规则 |
| [DA 结构解析](docs/DA%20结构解析.md) | F2MC-8FX 芯片内嵌下载算法（Download Algorithm）与系列匹配说明 |
| [F2MC-LINK v1.2 原理图](diagram/F2MC-LINK_v1.2.pdf) | 最新版硬件原理图 PDF（[v1.1 历史原图](diagram/F2MC-LINK_v1.1.pdf)） |

<details>
<summary><b>🔧 展开查看目录结构与固件 / 上位机编译命令</b></summary>

#### 仓库结构

```text
F2MC-8FX-Programmer/
├── diagram/              # F2MC-LINK v1.2 原理图与 v1.1 历史原图
├── docs/                 # 上位机、固件、协议、DA 解析与供电排障手册
│   ├── assets/           # README 图标素材
│   └── references/       # 参考芯片手册与规范
├── firmware/             # 编程器固件（STM32F103C8T6，CubeMX HAL + RT-Thread Nano）
├── hmi/                  # Rust 上位机工作区
│   ├── crates/
│   │   ├── f2mc-core/    # F2MC 协议、型号库、HEX 解析与烧录流程库
│   │   ├── stm32-flash/  # 基于 probe-rs 的 STM32 烧录封装
│   │   ├── f2mc-gui/     # 工业风图形上位机（产出 f2mc-studio-gui）
│   │   └── f2mc-cli/     # 命令行与 OpenOCD 桥接（产出 f2mc-studio-cli）
│   └── openocd/          # F2MC 桥接与 STM32 OpenOCD 配置文件
├── README.md             # 简体中文说明
├── README.en.md          # English README
└── LICENSE               # GPL-3.0 协议
```

#### 编译上位机（需 Rust ≥ 1.92）

```bash
cd hmi
cargo build --release -p f2mc-gui -p f2mc-cli
# 产物位于 hmi/target/release/f2mc-studio-gui(.exe) 与 f2mc-studio-cli(.exe)
```

#### 编译固件（STM32CubeMX + STM32CubeIDE）

1. 用 STM32CubeMX 打开 `firmware/F2MC-LINK.ioc` 生成代码（已设为 STM32CubeIDE / ARM-GCC）。
2. 用 STM32CubeIDE 导入编译得到 `F2MC-LINK.hex`（注意 CubeMX 重新生成后按 [固件使用说明](docs/固件使用说明.md) 检查手改项）。
3. 经编程器自身的 SWD 接口（PA13 / PA14）烧录固件。

</details>

---

## 🙏 致谢与参考

- [BruceSuen/8FX-MCU](https://github.com/BruceSuen/8FX-MCU) —— New8FX 串行编程规范 PDF 与官方 BGM 适配器固件参考
- [mnaberez/f2mc8dasm](https://github.com/mnaberez/f2mc8dasm) —— F2MC-8FX DA 线性反汇编参考
- [CMSIS-DAP](https://github.com/ARM-software/CMSIS-DAP) / [DAPLink](https://github.com/ARMmbed/DAPLink) —— 标准调试器固件参考
- [probe-rs](https://probe.rs) —— 上位机 STM32 烧录支持
- [RT-Thread Nano](https://www.rt-thread.io/) —— 固件嵌入式 RTOS
- 富士通 SOFTUNE 随附 FGM Monitor —— 在线调试功能参考

---

## 📄 许可证

本项目基于 [GPL-3.0 协议](LICENSE) 开源。
