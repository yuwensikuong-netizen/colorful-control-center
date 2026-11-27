# 七彩虹笔记本控制中心 Linux 完整移植版（Colorful Control Center 3.0 for Linux）

[![License: GPL v2+](https://img.shields.io/badge/License-GPLv2%2B-blue.svg)](LICENSE)
![Platform: Linux x86_64](https://img.shields.io/badge/Platform-Linux%20x86__64-informational)
![Tech: Rust + Tauri v2 + Vue 3](https://img.shields.io/badge/Stack-Rust%20%7C%20Tauri%20v2%20%7C%20Vue%203-orange)

面向 **七彩虹将星 X15 AT 22（Intel i5-12500H + RTX 3060）** 及同源蓝天（Clevo）模具七彩虹笔记本（将星 X15 / X16 / X17、隐星 P15 等）的原生 Linux 控制中心套件——包含 **DKMS 内核驱动、Root 后台守护进程、全功能 CLI 客户端与 Tauri v2 桌面图形界面**。

---

## 实机界面预览

![七彩虹控制中心系统总览](docs/assets/screenshot-dashboard.png)

---

## 已实机验证环境与适用机型

- **已验证真机**：`COLORFUL X15 AT 22`（BIOS `1.07.09TOYC9`，Intel Core i5-12500H + NVIDIA GeForce RTX 3060 Laptop GPU，NVIDIA 驱动 `595.99.02`）
- **验证系统**：`Linux Mint 22.3`（Cinnamon X11），内核 `7.0.0-44-generic`（已关闭 Secure Boot）
- **预期兼容机型**：使用 Clevo CC3.0（`ACPI\CLV0001` `_DSM` 或 `WMI ABBC0F6D / ABBC0F6B`）接口的七彩虹将星 / 隐星系列及同代蓝天模具笔记本。未在白名单确认过的未知机型会自动激活只读安全守卫（可通过 `--force-write` 或 `COLORFUL_FORCE_WRITE=1` 显式解除）。

---

## v1.1.1 亮点

- **6 页精简界面**：总控与场景 / 风扇散热 / 键盘灯光 / 电池与续航 / CPU & GPU 超频 / 热键与改键宏；首页 4 张一键场景卡（静音办公、日常均衡、满血游戏、离电长续航）。
- **本机不支持的功能自动整卡隐藏**（如清灰、电池校准、CPU 降压、光条），日常界面全大白话，技术细节折叠收纳。
- **统一暗色控件**：自绘暗色下拉 `DarkSelect`，不再出现 WebKitGTK 原生白色下拉/数字框。
- **单区键盘真动效**：呼吸 / 七彩循环 / 波浪流光 / 动感舞蹈 / 节奏律动 / 闪光脉冲 / 随机闪烁，由守护进程软件驱动（约 13 帧/秒，静态时零唤醒，休眠自动暂停恢复），界面虚拟键盘同步预览。

---

## 核心特性（9 大原厂模块完整落地）

1. **系统总览 & 性能模式**：4 档电源模式（省电 / 安静 / 娱乐 / 性能）、独显直连 MUX 切换（MSHybrid / Discrete / iGPU，仅写入 BIOS 暂存区不强制重启）、CPU/GPU/双风扇/内存/功耗实时监控、快捷开关（触控板、摄像头、飞行模式、左 Win 键禁用、屏幕亮度）、10 档原厂强调色皮肤；切换电源模式时自动释放风扇手动 `Max` 锁定回温控。
2. **风扇转速控制与防尘清灰**：Auto / Max / Silent / Max-Q / Custom / Turbo 档位（界面自动隐藏当前机型不支持的 `Max-Q`）、**交互式 4 节点自定义曲线编辑器**（写入 EC Block 14 并经 Block 13 读回校验）、全局转速偏移、防尘风扇清灰及定时调度（>50% 风扇负载时安全禁止触发）。
3. **LED 键盘背光与光条**：原生兼容 **WMI 单区/三区背光（CMD `0x67`）**、**ITE 8910 逐键 RGB（`048D:8910`）** 与 **ITE 8297 光条（`048D:8297`）**，支持动画速度调节、静态模式退出动画、睡眠计时、开机引导灯效，**开机与休眠唤醒自动恢复灯光**，按硬件能力自动裁剪单区/多区/光条选项。
4. **电池健康与 FlexiCharger 限充**：电量/健康度/设计容量/循环次数/实时功率监控、FlexiCharger 自定义起止充电阈值（Block 4 `0x1F` + `CMD 118` 双通道并经 **`EC 0x77` 读回校验**）、自动检测固件是否支持插电受控校准。
5. **节能工具与刷新率切换**：1 秒/1 分钟功耗历史曲线、避峰节能双时间段调度（EC `CMD 118`）、X11（`xrandr`）与 Wayland（`wlr-randr`）面板低刷新率一键切换。
6. **Fn 硬件快捷键与 OSD 浮层**：驱动层同时订阅 `ACPI\CLV0001` Notify 与 WMI `ABBC0F6B` 事件，经 D-Bus 推送实时 OSD 浮层（支持开关、停留时长与底部/右上角/正中位置），关闭主窗口自动隐藏到系统托盘并支持 **`Fn+Esc` 快捷键重新唤起**。
7. **Flexikey 键鼠改键、宏与按键热图**：基于 Linux `evdev` + `uinput`（**同时兼容 Wayland 与 X11**），支持单键重映射、文本宏、应用启动、多套配置、按键频次热力图及紧急解除组合键（`Ctrl+Alt+Shift+Backspace`）。
8. **CPU 功耗墙与电压调校**：Intel RAPL PL1 / PL2 / Tau 实时读写与校验、Turbo Boost 开关、频率上限、EPP 能效偏好、Intel MSR `0x150` 三平面电压偏移（自动检测 Secure Boot 与 12 代 H 系列 BIOS 锁）。
9. **GPU 超频与 Dynamic Boost**：动态加载 `libnvidia-ml.so.1`（零硬依赖），支持 NVML 核心/显存频率偏移及 `nvidia-powerd` / `nvidia-dbus.conf` 一键修复。

---

## 安装前必看：避免与 TUXEDO / Clevo 第三方驱动冲突

如果你的系统之前安装过 `tuxedo-drivers` / `tuxedo-control-center` 或其他 `clevo_acpi` / `clevo_wmi` 内核模块，它们会与本控制中心抢占 `CLV0001` 及 WMI 通道，导致 EC 写入冲突或物理 `Fn` 热键失效。

建议先执行**可逆隔离**（停用服务并加入内核模块黑名单）：

```bash
# 1. 停用 TUXEDO 守护进程
sudo systemctl disable --now tccd.service tccd-sleep.service 2>/dev/null || true

# 2. 卸载冲突内核模块并加入黑名单
sudo modprobe -r clevo_acpi clevo_wmi tuxedo_io tuxedo_keyboard 2>/dev/null || true
sudo tee /etc/modprobe.d/blacklist-tuxedo-for-colorful.conf >/dev/null <<'EOF'
blacklist clevo_acpi
blacklist clevo_wmi
blacklist tuxedo_keyboard
blacklist tuxedo_io
EOF
```

---

## 快速安装指南

### 方式 1：直接下载安装 Release `.deb`（Debian / Ubuntu / Linux Mint / Deepin）

从本仓库 **GitHub Releases** 下载最新 `colorful-control-center_1.1.1_amd64.deb` 及 `SHA256SUMS` 校验后安装：

```bash
sha256sum -c SHA256SUMS
sudo apt install ./colorful-control-center_1.1.1_amd64.deb
```

### 方式 2：Ubuntu / Debian / Linux Mint 从源码编译打包

1. **安装系统编译依赖与内核头文件**：
   ```bash
   sudo apt update
   sudo apt install -y \
     build-essential dkms linux-headers-"$(uname -r)" pkg-config \
     libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
     librsvg2-dev libssl-dev libdbus-1-dev libudev-dev rfkill libnotify-bin
   ```
2. **准备工具链**：需要 **Rust 稳定版**（建议通过 [rustup](https://rustup.rs/) 安装，Ubuntu 24.04 自带 `rustc 1.75` 版本偏旧无法编译本工程）和 **Node.js 20+**。
3. **编译并打包安装**：
   ```bash
   cargo build --release --workspace
   (cd gui && npm ci && npm run build)
   (cd gui/src-tauri && cargo build --release)
   bash packaging/debian/build-deb.sh
   sudo apt install --reinstall ./dist/colorful-control-center_1.1.1_amd64.deb
   ```

### 方式 3：Arch Linux / CachyOS / Manjaro（`PKGBUILD`）与通用安装脚本

- **Arch 系**：
  ```bash
  cd packaging/arch
  makepkg -si
  ```
- **Fedora 或其他发行版通用脚本**（先确保已编译二进制或已配置 Rust/Node 工具链）：
  ```bash
  sudo bash packaging/install.sh
  ```

---

## 使用、命令行与模拟预览

- **桌面客户端**：在应用菜单搜索 **「七彩虹控制中心」**，或终端运行 `colorful-control-center`（点击右上角关闭按钮会最小化到系统托盘后台，托盘右键可退出）。
- **只读硬件自检**：
  ```bash
  colorful-cc-probe
  # 或源码目录内运行：bash scripts/probe-hardware.sh
  ```
- **命令行客户端 `colorful-cc-ctl`**：
  ```bash
  colorful-cc-ctl status
  colorful-cc-ctl --json status
  colorful-cc-ctl power quiet
  colorful-cc-ctl fan-mode auto
  colorful-cc-ctl kbd --color 00A8FF --brightness 4 --effect static
  colorful-cc-ctl battery-limit --enable --start 70 --stop 80
  ```
- **无驱动/开发模拟模式**（无需加载内核驱动即可在任意 Linux 桌面体验完整界面）：
  ```bash
  colorful-ccd --mock --session &
  colorful-control-center
  ```

---

## 已知说明与故障排查

1. **NVIDIA 专有驱动桌面端防闪退**：部分环境下 `webkit2gtk-4.1` 启用 DMA-BUF 渲染会在 `libnvidia-eglcore.so` 发生段错误；本应用已在桌面启动器与二进制入口默认注入 `WEBKIT_DISABLE_DMABUF_RENDERER=1`，开箱即避免崩溃。
2. **Secure Boot 与 DKMS 签名**：如果开启了 Secure Boot 且未导入本地 MOK 密钥，内核会拒绝加载未签名的 `colorful_clevo_acpi.ko`，请关闭 Secure Boot 或使用系统 MOK 工具完成签名后重启加载。
3. **插电电池校准支持情况**：不同 BIOS 对 `CMD 16 (bit 9)` 插电断 AC 放电寄存器的开放情况不同；若固件未开放，界面会自动整卡隐藏「电池校准」入口，可采用拔电自然放电至 10% 以下再充满的手动校准方式（FlexiCharger 充电上限保护仍可正常使用）。
4. **进一步分步验证手册**：参见 [真机分步安全验证手册](docs/HARDWARE_VERIFICATION.md) 与 [硬件协议规范](docs/PROTOCOL.md)。

---

## 目录结构

```text
colorful-cc/
├── driver/            # DKMS 内核驱动 (colorful_clevo_acpi.c: ACPI\CLV0001 _DSM + WMI + hwmon + leds + input)
├── crates/
│   ├── cc-protocol/   # 共享数据模型与 DCHU / WMI / USB HID 字节编码器
│   ├── colorful-ccd/  # Root systemd 守护进程 (D-Bus, 休眠唤醒恢复, RAPL/NVML/hidraw/evdev)
│   └── colorful-cc-ctl/ # 全功能 CLI 客户端
├── gui/               # Tauri v2 + Vue 3 + TypeScript 桌面控制中心 + 系统托盘
├── packaging/
│   ├── debian/        # .deb 打包脚本 (build-deb.sh)
│   ├── arch/          # Arch / CachyOS PKGBUILD
│   └── install.sh     # 通用安装脚本
├── scripts/
│   └── probe-hardware.sh # 真机 100% 只读硬件诊断脚本
└── docs/
    ├── PROTOCOL.md    # 硬件协议规范
    └── HARDWARE_VERIFICATION.md # 真机分步安全验证手册
```

---

## 贡献与新机型反馈

欢迎提交 Issue 或 Pull Request！如果你希望适配其他七彩虹或蓝天模具机型，请使用 **Hardware Support** Issue 模板并附上 `colorful-cc-probe` 的只读探测输出与 `colorful-cc-ctl --json status` 摘要。

## 免责声明与开源协议

- 本项目基于 **GPL-2.0-or-later** 协议开源，完整许可证见 [LICENSE](LICENSE)。
- 本项目为社区独立开发维护的 Linux 开源工具，与 **七彩虹（Colorful）** 及 **蓝天电脑（Clevo）** 官方无任何隶属或授权关系。涉及 EC 寄存器写入、风扇曲线、CPU/GPU 功耗及频率调校的功能请谨慎使用并自行承担风险。
