<div align="center">

<img src="docs/assets/logo.png" width="96" height="96" alt="F2MC-8FX Programmer Logo" />

# F2MC-8FX Programmer

**One open-source board, two jobs: a dedicated Fujitsu F2MC-8FX MCU programmer and a standard STM32 CMSIS-DAP debugger/flasher — driverless over USB on Windows, Linux, and macOS.**

<p align="center">
  <a href="docs/上位机使用说明.md"><img src="https://img.shields.io/badge/Studio%20%26%20FW-v0.3.0-1F6FEB?style=flat-square" alt="Version" /></a> <a href="diagram/F2MC-LINK_v1.2.pdf"><img src="https://img.shields.io/badge/Hardware-F2MC--LINK%20v1.2-2EA44F?style=flat-square" alt="Hardware" /></a> <a href="docs/通信协议约定.md"><img src="https://img.shields.io/badge/USB-CMSIS--DAP%20v1%2Fv2-007ACC?style=flat-square" alt="CMSIS-DAP" /></a> <a href="hmi/Cargo.toml"><img src="https://img.shields.io/badge/Host-Rust%20%2F%20egui-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust" /></a> <a href="LICENSE"><img src="https://img.shields.io/github/license/EPCN-fla/F2MC-8FX-Programmer?style=flat-square&color=orange" alt="License" /></a> <a href="https://github.com/EPCN-fla/F2MC-8FX-Programmer/stargazers"><img src="https://img.shields.io/github/stars/EPCN-fla/F2MC-8FX-Programmer?style=flat-square" alt="Stars" /></a>
</p>

[简体中文](README.md) &nbsp;|&nbsp; **English**

[Why Build It](#features) · [Quick Start](#quick-start) · [Wiring Rules](#wiring) · [Host Apps & CLI](#host-tools) · [How It Works](#architecture) · [Docs & Build](#docs)

</div>

---

<a id="features"></a>

## ✨ What Does It Do?

Flashing legacy Fujitsu **F2MC-8FX** microcontrollers usually meant hunting down rare official adapters and wrestling with clunky tools. **F2MC-8FX Programmer (F2MC-LINK)** open-sources the schematic, firmware, and cross-platform Rust host suite in one place:

- **🔀 Two Programmers in One Board**: Flashes, verifies, reads back, and unlocks **Fujitsu F2MC-8FX** MCUs over single-wire DBG — and doubles as a standard **STM32 CMSIS-DAP (SWD)** probe so you do not need to juggle hardware.
- **🔌 Driverless Everywhere**: Exposes both **CMSIS-DAP v1 (HID)** and **v2 (Bulk)** over one USB port — plug-and-play WinUSB on Windows 8.1/10/11, **driverless HID even on Windows 7**, plus native support on Linux and macOS.
- **🛡️ Built-In Anti-Brick Safety**: Covers **216 F2MC-8FX parts** (auto-blocking incompatible chips), backs up and restores each chip's factory CR clock calibration around erases, and monitors 5 V output in real time (v0.3.0) with manual confirmation on severe undervoltage.
- **🧰 Three Ways to Use It**: Use the **F2MC Studio GUI** (`f2mc-studio-gui`), script or bridge with the **CLI / OpenOCD shim** (`f2mc-studio-cli`), or pair it directly with our companion VS Code extension **[F2MC-8FX Workbench](https://github.com/EPCN-fla/F2MC-8FX-Workbench)** for one-key `F8` flashing.

---

<a id="quick-start"></a>

## 🚀 Quick Start

Go from blank PCB to your first flashed chip in 4 steps:

```mermaid
flowchart LR
    A["1. Build PCB & Flash FW"] --> B["2. Wire J2 Pins"]
    B --> C["3. Launch F2MC Studio"]
    C --> D["4. Pick MCU · Drop File · Program"]
```

1. **Build the Board & Flash Firmware**: Build from [F2MC-LINK v1.2 Schematic](diagram/F2MC-LINK_v1.2.pdf) (STM32F103C8T6), compile `firmware/` to `F2MC-LINK.hex`, and flash it via the board's own SWD header (PA13/PA14).
2. **Build the Host Apps**: Run `cargo build --release -p f2mc-gui -p f2mc-cli` inside `hmi/` to produce `f2mc-studio-gui.exe` and `f2mc-studio-cli.exe` (see [Docs & Build](#docs)).
3. **Flash an F2MC-8FX Chip**: Launch `f2mc-studio-gui` → pick **F2MC-8FX** → connect → search and select your MCU → drag in a `.mhx` or `.hex` file → click **Program** (~25–40 s for a full 36 KB chip).
4. **Flash or Debug STM32**: Switch `f2mc-studio-gui` to **STM32** mode for auto-detected one-click flashing, or use **OpenOCD / probe-rs / pyOCD / STM32CubeIDE / Keil** directly with CMSIS-DAP.

---

<a id="wiring"></a>

## ⚠️ Hardware & Wiring Rules (Read Before Plugging In)

> Always follow the **[F2MC-LINK v1.2 Schematic](diagram/F2MC-LINK_v1.2.pdf)** ([v1.1](diagram/F2MC-LINK_v1.1.pdf) is archived for legacy boards only). Check these connections before powering up:

| J2 Pin | Signal | For F2MC-8FX | For STM32 (SWD) |
| :---: | :--- | :--- | :--- |
| **1** | **Switched 5 V (`5V_OUT`)** | ✅ Target VCC (switched by firmware) | ❌ Leave disconnected |
| **2** | **Always-on 3.3 V (`3V3`)** | ❌ **Must stay disconnected** | ✅ Target 3.3 V (optional if self-powered) |
| **3** | **DBG / SWDIO** | ✅ Target DBG | ✅ Target SWDIO |
| **4** | **SWCLK** | ❌ **Must stay disconnected** | ✅ Target SWCLK |
| **5** | **GND** | ✅ Target GND | ✅ Target GND |

- **Use Only One USB Port**: `J1` and `J4` share the same USB power and data lines — **never plug into both at once**.
- **Keep F2MC Target Boards Unpowered**: Never power the target board externally while flashing F2MC, and unplug UART adapters or debuggers that might back-power the MCU through I/O pins.
- **5 V F2MC Targets Only**: Parts that cannot tolerate 5 V or require a 10 V reset pulse are automatically blocked by the host software.
- **One Target Family at a Time**: Pin 3 is shared between DBG and SWDIO; disconnect any F2MC board before using SWD on an STM32. If you run into brownouts or communication stalls, follow the [Power Troubleshooting & Recovery Guide](docs/供电排障与恢复.md).

---

<a id="host-tools"></a>

## 💻 Host Apps & CLI (F2MC Studio)

The host suite lives in `hmi/` (Rust) and gives you three clean workflows:

| Tool | Best For | Highlights |
| :--- | :--- | :--- |
| **Desktop GUI**<br/>`f2mc-studio-gui` | Daily bench work, production flashing, live voltage checks | F2MC & STM32 modes, English/Chinese UI, Light/Dark themes, drag-and-drop flashing, live 5 V voltage status bar, Full/Compact readout export, filterable log export |
| **Command Line**<br/>`f2mc-studio-cli` | Scripts, CI pipelines, link recovery | Native subcommands (`probes`, `program`, `verify`, `erase`, `readout`, `recover`) plus an `--openocd` compatibility bridge |
| **VS Code Extension**<br/>[F2MC-8FX Workbench](https://github.com/EPCN-fla/F2MC-8FX-Workbench) | Coding & flashing in one window | No separate host app required — press `F7` to build, `F8` to flash, and `F9` to erase right inside VS Code |

### Quick CLI Cheat Sheet

```bash
# List connected programmer channels
f2mc-studio-cli probes

# Flash firmware (auto-detects Intel HEX and Motorola S-record)
f2mc-studio-cli program app.mhx --chip MB95F636H

# Read-only verification (never erases; stops on locked chips)
f2mc-studio-cli verify app.mhx --chip MB95F636H

# Read back real Flash segments to a backup file
f2mc-studio-cli readout backup.hex --chip MB95F636H

# Full chip erase (also unlocks read-protected chips)
f2mc-studio-cli erase --chip MB95F636H

# Link recovery (⚠️ erases all user firmware — use with care)
f2mc-studio-cli recover --chip MB95F636H

# OpenOCD-compatible bridge mode (drop-in replacement for external tools)
f2mc-studio-cli --openocd -f hmi/openocd/f2mc-target.cfg -c "program app.hex verify reset exit"
```

<details>
<summary><b>🛡️ Expand F2MC Safety Flow & 5V_OUT Voltage Tiers</b></summary>

Every erase/program job follows the v0.3.0 safety pipeline to protect factory clock calibration and guard against brownout corruption:

```mermaid
flowchart LR
    A["Connect & Check FW"] --> B["Back Up Factory CR Trim"]
    B --> C["Check 5V_OUT Voltage"]
    C -->|"Normal / Slight Drop (≥3.8V)"| D["Single Chip Erase"]
    C -->|"Severe Undervoltage (3.5~3.8V)"| C1["Prompt User Confirmation"]
    C1 -->|"Approved"| D
    D --> E["Restore & Verify CR Trim"]
    E --> F["Chunked Write & Readback Verify"]
    F --> G["Optional Lock / Reset & Run"]
```

| Programmer 5V_OUT | Tier | Write / Erase Policy |
| :---: | :---: | :--- |
| `4.500–5.500 V` | **Normal** | Runs directly |
| `4.200–4.499 V` | **Drop** | Runs directly and logs the drop |
| `3.800–4.199 V` | **Warning** | Warns to inspect wiring/load; no modal prompt |
| `3.500–3.799 V` | **Severe Undervoltage** | GUI prompts for **single-job confirmation** (CLI refuses auto-approval) |
| `< 3.500 V` / `> 5.500 V` / ADC fault | **Blocked** | Power cut immediately; cannot be bypassed |

- **Automatic Image Cleaning**: Strips NVR calibration bytes (`0xFFBB–0xFFBF`) and the security byte (`0xFFFC`) automatically to prevent accidental lockouts or calibration loss; rejects conflicting or out-of-range records before erasing.
- **No Blind Retries**: Physical chip erase runs once; on timeout, the host stops immediately to preserve state — do not unplug USB blindly, and follow the [Power Troubleshooting & Recovery Guide](docs/供电排障与恢复.md).

</details>

---

<a id="architecture"></a>

## 🧭 How It Works

The stack has three clean layers: **host tools** send USB commands to **F2MC-LINK (STM32F103)**, which routes vendor command `0x80` to the single-wire DBG New8FX engine and standard DAP commands `0x00–0x7F` to the ARM SWD engine.

```mermaid
flowchart LR
    subgraph PC["Host Computer"]
        GUI["f2mc-studio-gui<br/>Desktop GUI"]
        CLI["f2mc-studio-cli<br/>CLI / OpenOCD Shim"]
        EXT["F2MC-8FX Workbench<br/>VS Code Extension"]
        OC["OpenOCD / probe-rs / pyOCD"]
    end

    subgraph LINK["F2MC-LINK Programmer (STM32F103)"]
        USB["CMSIS-DAP v1 (HID) + v2 (Bulk)"]
        V["Vendor Engine (0x80)<br/>New8FX + 5V Monitor"]
        S["Standard SWD Engine (0x00~0x7F)"]
        USB --> V
        USB --> S
    end

    subgraph MCU["Target MCU"]
        F2MC["Fujitsu F2MC-8FX<br/>(Single-wire DBG + Switched 5V)"]
        STM["STM32 Family<br/>(SWDIO + SWCLK)"]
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

## 📚 Documentation & Building from Source

Detailed technical guides (in Chinese) live in `docs/`:

| Document | What's Inside |
| :--- | :--- |
| [Host Software Guide](docs/上位机使用说明.md) | Full F2MC Studio GUI walkthrough, CLI options, OpenOCD shim, and STM32 flashing |
| [Firmware Guide](docs/固件使用说明.md) | Hardware circuit notes, CubeMX/STM32CubeIDE build steps, New8FX timing, and SWD engine |
| [Power Troubleshooting & Recovery](docs/供电排障与恢复.md) | Fixing brownouts, isolating back-power, and step-by-step field recovery |
| [Protocol Specification](docs/通信协议约定.md) | Host ↔ Programmer L1 framing, status codes, voltage authorization, and session rules |
| [DA Format Analysis](docs/DA%20结构解析.md) | Embedded F2MC-8FX Download Algorithm structure and family matching |
| [F2MC-LINK v1.2 Schematic](diagram/F2MC-LINK_v1.2.pdf) | Current hardware schematic PDF ([v1.1 archive](diagram/F2MC-LINK_v1.1.pdf)) |

<details>
<summary><b>🔧 Repository Layout & Build Instructions</b></summary>

#### Repository Layout

```text
F2MC-8FX-Programmer/
├── diagram/              # F2MC-LINK v1.2 schematic & v1.1 archive
├── docs/                 # Host, firmware, protocol, DA, and recovery guides
│   ├── assets/           # README logo assets
│   └── references/       # Reference datasheets & specs
├── firmware/             # Programmer firmware (STM32F103C8T6, CubeMX HAL + RT-Thread Nano)
├── hmi/                  # Rust host workspace
│   ├── crates/
│   │   ├── f2mc-core/    # F2MC protocol, chip table, HEX parser & flash flows
│   │   ├── stm32-flash/  # STM32 flashing wrapper powered by probe-rs
│   │   ├── f2mc-gui/     # Industrial desktop GUI (builds f2mc-studio-gui)
│   │   └── f2mc-cli/     # CLI + OpenOCD shim (builds f2mc-studio-cli)
│   └── openocd/          # F2MC bridge & STM32 OpenOCD config files
├── README.md             # Chinese README
├── README.en.md          # English README
└── LICENSE               # GPL-3.0 License
```

#### Build Host Apps (Rust ≥ 1.92)

```bash
cd hmi
cargo build --release -p f2mc-gui -p f2mc-cli
# Outputs: hmi/target/release/f2mc-studio-gui(.exe) and f2mc-studio-cli(.exe)
```

#### Build Firmware (STM32CubeMX + STM32CubeIDE)

1. Open `firmware/F2MC-LINK.ioc` in STM32CubeMX and generate code (configured for STM32CubeIDE / ARM-GCC).
2. Import and build in STM32CubeIDE to produce `F2MC-LINK.hex` (re-apply any manual hooks listed in the [Firmware Guide](docs/固件使用说明.md) after regenerating).
3. Flash `F2MC-LINK.hex` over the programmer's onboard SWD pins (PA13 / PA14).

</details>

---

## 🙏 Credits & References

- [BruceSuen/8FX-MCU](https://github.com/BruceSuen/8FX-MCU) — New8FX serial programming spec PDF and official BGM adapter firmware reference
- [mnaberez/f2mc8dasm](https://github.com/mnaberez/f2mc8dasm) — F2MC-8FX Download Algorithm disassembly reference
- [CMSIS-DAP](https://github.com/ARM-software/CMSIS-DAP) / [DAPLink](https://github.com/ARMmbed/DAPLink) — Reference debugger firmware
- [probe-rs](https://probe.rs) — Host STM32 flashing backend
- [RT-Thread Nano](https://www.rt-thread.io/) — Embedded RTOS for firmware
- Fujitsu SOFTUNE FGM Monitor — On-chip debug reference

---

## 📄 License

Licensed under the [GPL-3.0 License](LICENSE).
