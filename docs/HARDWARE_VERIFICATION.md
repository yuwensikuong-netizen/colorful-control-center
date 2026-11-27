# 七彩虹将星 X15 AT 2022（i5-12500H）Linux 真机分步安全验证手册

为确保在真机上安全、可控地验证所有 EC / ACPI / HID 通道，请按以下四个阶段循序渐进执行。

---

## 阶段 1：100% 只读硬件探测（零写入）

在安装或加载驱动前，先运行只读诊断脚本：
```bash
bash scripts/probe-hardware.sh
```
重点确认以下输出：
1. `ACPI Found`: 是否存在 `/sys/bus/acpi/devices/CLV0001*`（将启用原生 `_DSM` 通道）
2. `WMI GUID Found`: 是否存在 `ABBC0F6D-8EA1-11D1-00A0-C90629100000` 和 `ABBC0F6B-...`
3. `USB ITE Device`: 若存在 `048D:8910` 表示逐键 RGB，若不存在则自动采用 WMI `CMD 0x67` 单区/三区背光。

---

## 阶段 2：加载内核驱动并验证只读遥测

安装软件包后检查驱动与服务状态：
```bash
dmesg | grep colorful_clevo
ls -l /dev/colorful_clevo
sensors | grep -A 8 colorful_clevo
colorful-cc-ctl status
```
若 `colorful-cc-ctl status` 能正确显示 CPU/GPU 温度、风扇 RPM 与 `backend_mode: acpi_dsm`（或 `wmi_wmbb`），说明底层 ACPI/WMI 通道已打通！

---

## 阶段 3：低风险功能写入验证（灯光 → 电源模式 → 充电上限）

1. **键盘背光（最安全，零热风险）**：
   ```bash
   colorful-cc-ctl kbd --color 00A8FF --brightness 4 --effect static
   colorful-cc-ctl kbd --color FF006C --brightness 4 --effect breath
   ```
2. **电源模式与风扇**：
   ```bash
   colorful-cc-ctl power entertainment
   colorful-cc-ctl fan-mode max
   sleep 3
   colorful-cc-ctl status   # 观察风扇 RPM 上升
   colorful-cc-ctl fan-mode auto
   ```
3. **电池 FlexiCharger 充电上限**：
   ```bash
   colorful-cc-ctl battery-limit --enable --start 70 --stop 80
   ```
4. **Fn 快捷键与 OSD**：按物理 `Fn+1` / `Fn+F4` / `Fn+F5`，观察桌面 OSD 提示是否即时弹出。

---

## 阶段 4：高级功能验证（自定义风扇曲线、CPU RAPL、GPU Dynamic Boost）

1. 在桌面端「风扇与防尘清灰」中拖动节点 2 / 节点 3 并点击「写入 EC 并校验曲线」，观察底部状态栏出现 **绿色圆点 + `[Block13 verified]`**。
2. 在「CPU 功耗与电压」中：i5-12500H 默认 BIOS 锁定 MSR 0x150 电压偏移（界面会自动提示并保护），可安全调整 **PL1（如 45W–65W）/ PL2（如 80W–105W）/ EPP**。
3. 在「GPU 超频与满血」中查看 `nvidia-powerd` 与 `nvidia-dbus.conf` 状态，若缺失点击「一键修复 Dynamic Boost」。
4. 若需测试 **显卡直连切换（GPU MUX）**：点击「独显直连」后程序仅写入 BIOS/EC 暂存区不会强制重启；手动重启后执行 `lspci | grep -i vga` 验证是否已切换为纯独显输出。
