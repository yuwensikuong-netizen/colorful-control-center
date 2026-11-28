# 更新日志 (Changelog)

All notable changes to this project will be documented in this file.

## [1.2.0] - 2026-11-28

### 真机审计全面加固与可靠性升级 / Hardware Truthfulness, Security Hardening & Reliability

- **GPU MUX 1-based 协议与跨重启校验**：
  - `GpuMuxMode` 统一为 1-based 枚举（`1=Integrated` / `2=Discrete` / `3=MsHybrid` / `4=Dds`），严格对齐 DSDT `PK04(0x15/0x16)`，移除不存在的 `CMD 121 sub 11` 回退及静默回退解析。
  - 启动时探测 `supported_mux_modes` 与 `prime-select` 图形栈状态，界面按固件支持列表门控（不支持模式置灰禁用并标明固件不支持）；切换时仅持久化 `pending_gpu_mux_mode` 与 `boot_id`，不再提前改写当前生效模式。
  - 下次开机自动对账真实硬件模式，若重启后未生效则清除 `pending` 并上报清晰 `gpu_mux_error` 告警横幅。
- **Polkit / D-Bus / udev 安全加固与本地提权根除**：
  - 新增 `com.colorful.controlcenter.policy` 分级策略：`com.colorful.controlcenter.manage` 为 `allow_active=yes`，`com.colorful.controlcenter.overclock` 为 `allow_active=auth_admin_keep`（`allow_inactive=no`、`allow_any=no`）；守护进程全部写接口在内部通过 D-Bus 发送者 UID 查询与 Polkit `CheckAuthorization` 分级鉴权，非活跃/远程/调用失败均 `fail-closed` 拒绝（`AccessDenied`）。
  - 收紧 D-Bus 策略 `com.colorful.ControlCenter.conf`：在 `context="default"` 下禁止非 `root` 抢占 `com.colorful.ControlCenter` 服务名并仅允许接口通信进入守护进程入口，移除废弃的 `at_console="true"` 块，写操作权限统一由守护进程内部 UID + Polkit 鉴权把关。
  - **消除 root `sh -c` 提权路径**：`Flexikey` 的 `LaunchApp` 动作从守护进程解耦为 D-Bus `LaunchAppRequested(target_uid, command)` 信号，仅向活跃本地图形会话 UID 投递；桌面客户端校验 D-Bus 服务 owner 并核对本机 UID 一致后以当前普通用户身份执行。
  - 收口内核字符设备与 `udev` 规则：`/dev/colorful_clevo`、`/dev/uinput` 及 ITE RGB `hidraw` 设备统一收紧为 `0600 root:root`，彻底阻断 `plugdev`/`input` 组绕过守护进程直写 EC/注入按键。
- **诚实硬件读回校验与协议修正**：
  - 内核驱动 `clevo_eval_dsm` / `clevo_eval_wmi_int` 拦截 `0x80000002`（`-EOPNOTSUPP`）与 `0xFFFFFFFF`（`-EIO`）；全局消除写后吞错虚报 `verified: true`，无硬件读回能力的接口如实返回 `verified: false` 及原因。
  - `Silent` 风扇档位按 `support_silent_fan` 能力门控；`CMD 118` 避峰节能修正为 4 步编码（`0x01..0x04`）避免破坏 FlexiCharger；`CMD 79` 电源档映射与 DSDT 对齐。
  - `cpu_oc` 补齐 `intel-rapl-mmio:0` 与 `intel-rapl:0` 双域同步与校验，尊重硬件固件上限；`gpu_oc` 通过 NVML `PowerManagementLimitConstraints` 读取真实 `max_power_limit_w`（140W），动态探测 OC 与 `nvidia-powerd` 支持度并在写失败时保持内存态不被污染。
  - 电池信息支持 SBS 制造日期解码与循环次数真实性判定（固件返回 `0`/未知时展示「固件未提供」）。
- **全量持久化恢复、并发解耦与会话探测**：
  - `restore_persisted_state` 按「电源模式 → 风扇模式/偏移/曲线/防尘 → 键盘灯 → 充电限制(含显式关闭) → 避峰节能 → CPU 调优 → GPU 偏移 → 外设开关与低刷新率」顺序完整恢复，避免电源模式覆盖自定义调优。
  - 外部命令（`xrandr`/`wlr-randr`/`kscreen-doctor`/`xinput`/`rfkill`/`nvidia-settings`/`systemctl`）与 `flexikey` 启停移出全局 `Mutex`；`flexikey` 改用 `libc::poll` 与独立可中断宏回放线程；通过 `loginctl` 动态探测活跃 X11/Wayland 会话并在登录后自动补同步。
  - 守护进程新增 `SIGINT` + `SIGTERM` 优雅退出，退出前恢复电池校准 `AC_OFF=0` 并清理 `flexikey`。
- **桌面信号实时联动、暗色控件与打包统一**：
  - 新增 `StateChanged` D-Bus 信号，打通后端 → Tauri 托盘 `CheckMenuItem` → Vue 界面的实时同步；场景切换双向管理高/低刷新率。
  - `KeyboardLedView` 移除原生 `<input type="color">`，替换为纯 CSS 暗色自定义选色面板；`colorful-cc-ctl` 拒绝非法参数并严格检查 `ok`。
  - 统一 `install.sh`、`.deb` 与 `PKGBUILD` 的 systemd unit 安装路径至 `/usr/lib/systemd/system/colorful-ccd.service`（自动清理旧 `/etc/systemd/system/colorful-ccd.service` 普通文件），同步安装 Polkit 策略并补全运行时依赖声明。
- **单实例保护、开机自启与平滑升级**：
  - 新增基于 `flock` + Unix Domain Socket 的单实例守护（重复启动自动唤醒已有窗口，彻底根治重复托盘图标堆积）。
  - 新增 `--minimized` 静默驻留托盘启动模式与首页「开机自启并驻留托盘」快捷开关（原子覆盖 `$XDG_CONFIG_HOME/autostart/`）。
  - 修复 Debian `prerm` / `postinst` 升级生命周期（升级时不误拆 DKMS/systemd，温和结束旧 GUI 进程）；全局数值输入框统一接入 `clampInt` 防空值报错。

## [1.1.1] - 2026-11-27

### 体验重构与专项修复 / UX Overhaul & Fixes

- **界面重构**：精简为 6 大功能分区（总控与场景 / 风扇散热 / 键盘灯光 / 电池与续航 / CPU & GPU 超频 / 热键与改键宏）；首页 4 张一键场景卡（静音办公 / 日常均衡 / 满血游戏 / 离电长续航）；日常界面全大白话，技术细节统一折叠；本机不支持的功能（清灰、电池校准、CPU 降压、光条）整卡隐藏；切页遇未保存修改弹出三选项确认；遥测轻量轮询、托盘左键单击显示/隐藏、D-Bus 连接复用并自动重连。
- **深色控件统一**：新增通用暗色下拉组件 `DarkSelect`（支持键盘操作、外部点击关闭、靠底自动上翻）替换全部原生 `<select>`；全局启用 `color-scheme: dark` 并移除 WebKitGTK 的白色数字微调箭头，消除暗色界面中的刺眼白框。
- **单区键盘真实动效**：单区 WMI 键盘固件不执行内建灯效，现由 `colorful-ccd` 按需软件驱动（呼吸 / 七彩循环 / 波浪流光 / 动感舞蹈 / 节奏律动 / 闪光脉冲 / 随机闪烁，约 13 帧/秒）；静态或关灯时守护进程零唤醒，休眠前暂停、唤醒后恢复，并支持无操作自动熄灯；界面虚拟键盘同步实时预览。
- **反馈优化**：键盘实时调参成功静默下发并正确回读校验，不再弹出重复橙色提示；全局提示去重且最多同时 2 条。
- **后端修复**：修复 CPU 功耗墙 PL1 > PL2 倒挂；清灰能力实测探测；摄像头上电时序；EPP 策略同步；写回校验信息全部中文化。

## [1.0.0] - 2026-11-25

### 首次正式发布 / Initial Release

基于对 Windows 原版 **Colorful Control Center 3.0 (v3.77)** 的硬件通信协议分析，实现面向七彩虹（及同源蓝天 Clevo 模具）笔记本的完整原生 Linux 控制中心套件（内核驱动 + Rust 守护进程 + CLI + Tauri v2 桌面端）。

#### 核心功能 (9 大原厂模块)
- **系统总览 & 性能模式**：4 档电源模式（省电 / 安静 / 娱乐 / 性能）、独显直连 MUX 切换（MSHybrid / Discrete / iGPU，仅暂存不强制重启）、CPU/GPU/双风扇/内存/功耗实时监控、快捷开关（触控板、摄像头、飞行模式、左 Win 键禁用、屏幕亮度）、10 档原厂强调色皮肤。
- **风扇转速控制与防尘清灰**：Auto / Max / Silent / Max-Q / Custom / Turbo 档位控制、交互式 4 节点曲线编辑器（EC Block 14 写入 + Block 13 读回校验）、全局转速偏移、防尘风扇反转清灰及定时调度。
- **LED 键盘背光与光条**：原生支持 WMI 单区/三区背光（`CMD 0x67`）、ITE 8910 逐键 RGB（`048D:8910`）与 ITE 8297 光条（`048D:8297`），支持睡眠计时、开机引导灯效覆盖以及开机/休眠唤醒自动恢复。
- **电池健康与 FlexiCharger 限充**：实时电量/健康度/循环次数诊断、自定义起止充电阈值（Block 4 `0x1F` + `CMD 118` 双通道）与受控充放电校准向导。
- **节能工具与刷新率切换**：1 秒/1 分钟功耗历史曲线、避峰节能双时间段调度、X11 (`xrandr`) / Wayland (`wlr-randr`) 面板低刷新率切换。
- **Fn 硬件快捷键与 OSD**：内核驱动监听热键中断并通过 D-Bus `OsdTriggered` 信号推送非抢焦 OSD 浮层与托盘原生桌面通知。
- **Flexikey 键鼠宏与按键热图**：基于 `evdev` + `uinput`（Wayland & X11 通用），支持改键、文本宏、应用启动、按键热图及紧急解除组合键。
- **CPU 功耗墙与电压调校**：Intel RAPL PL1 / PL2 / Tau 读写校验、Turbo/频率上限/EPP 控制及 MSR `0x150` 电压偏移探测。
- **GPU 超频与 Dynamic Boost**：动态加载 `libnvidia-ml.so.1`，支持核心/显存频率偏移及 `nvidia-powerd` / `nvidia-dbus.conf` 一键修复。

#### 真机验证与关键修复 (`COLORFUL X15 AT 22` · Linux Mint 22.3 / Linux 7.0)
- **内核热键中断与亮度同步**：在 `colorful_clevo_acpi.c` 中通过 `acpi_fetch_acpi_dev` + `acpi_dev_install_notify_handler` 订阅 `ACPI\CLV0001` 原生热键通知，并在开机与 S3/S0ix 唤醒恢复中重调 `CMD 70` 重新激活热键标志及同步 `colorful::kbd_backlight` sysfs 亮度。
- **键盘背光 WMI `0x67` 协议修复**：补齐 `0xE0` 主使能位 `bit 14` (`0x4000`)、切回静态模式发送 `0x0000_0007`（`FCMD = 0xC2` 退出动态动画）、动画速度 `0xD0` 编码以及单区 RGB 白平衡修正，并根据硬件能力裁剪不支持的灯效/灯区界面。
- **Fn 快捷键真实硬件联动与 OSD 样式**：完整实现触控板（`xinput` + `CMD 0x2A`）、摄像头（USB sysfs + `CMD 0x22`）、飞行模式（`rfkill` + `CMD 0x20`）、`Fn+/` 预设换色、`Fn+1` Max/Auto 来回切换及 `Fn+3` 性能模式循环，落地 OSD 开关与右上角/正中/底部居中样式。
- **风扇与电池校准策略优化**：切换电源模式时自动释放非自定义的 `Max` 风扇锁定回 `Auto` 温控；根据 `support_maxq` 与 `CMD 16 (bit 9)` 隐藏不支持的 Max-Q 档位和插电强制放电校准入口，并在设置电池充电阈值后补充 `CMD 118 (0x05)` 保存触发与 `EC 0x77` 读回校验。
- **桌面端防闪退与托盘驻留**：启动时注入 `WEBKIT_DISABLE_DMABUF_RENDERER=1` 修复 WebKit2GTK 4.1 在 NVIDIA 专有驱动下的 `SkiaGPUWorker` 段错误崩溃；拦截主窗口关闭动作隐藏至系统托盘，支持 `Fn+Esc` 热键重新唤起窗口。
