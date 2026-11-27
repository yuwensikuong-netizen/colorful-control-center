#!/usr/bin/env bash
# 100% Read-Only Hardware Diagnostic Script for Colorful X15 AT 2022 & Clevo Laptops
set -euo pipefail

echo "============================================================"
echo " 七彩虹笔记本硬件只读诊断工具 (Colorful Control Center Probe)"
echo "============================================================"
echo "[1] DMI 机型与 BIOS 信息:"
for f in sys_vendor product_name product_version board_name bios_version; do
  printf "  %-18s: %s\n" "$f" "$(cat /sys/class/dmi/id/$f 2>/dev/null || echo N/A)"
done

echo ""
echo "[2] 内核与 CPU / 显卡:"
echo "  Kernel            : $(uname -r)"
echo "  CPU               : $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | xargs)"
if command -v lspci >/dev/null 2>&1; then
  lspci | grep -iE 'vga|3d|display' | sed 's/^/  GPU               : /'
fi

echo ""
echo "[3] ACPI CLV0001 / CLV0002 & Clevo WMI GUID 检测:"
ls -d /sys/bus/acpi/devices/CLV* 2>/dev/null | sed 's/^/  ACPI Found        : /' || echo "  ACPI CLV0001      : 未发现 (将自动尝试 WMI WMBB 通道)"
for g in ABBC0F6D-8EA1-11D1-00A0-C90629100000 ABBC0F6B-8EA1-11D1-00A0-C90629100000; do
  if ls /sys/bus/wmi/devices/${g}* >/dev/null 2>&1; then
    echo "  WMI GUID Found    : $g"
  else
    echo "  WMI GUID Missing  : $g"
  fi
done

echo ""
echo "[4] USB HID 逐键 RGB (048D:8910) & 光条 (048D:8297) 检测:"
if command -v lsusb >/dev/null 2>&1; then
  lsusb | grep -i '048d' | sed 's/^/  USB ITE Device    : /' || echo "  未检测到 048D USB HID 设备（说明键盘采用 WMI CMD 0x67 单区/三区背光）"
fi
for h in /sys/class/hidraw/hidraw*; do
  [ -e "$h/device/uevent" ] || continue
  if grep -qi '048D' "$h/device/uevent"; then
    echo "  HIDRAW Match      : /dev/$(basename "$h") -> $(grep HID_ID "$h/device/uevent")"
  fi
done

echo ""
echo "[5] 已加载驱动与设备节点检测:"
ls -l /dev/colorful_clevo 2>/dev/null || echo "  /dev/colorful_clevo: 尚未加载 colorful_clevo_acpi 模块"
ls -d /sys/class/leds/*kbd* 2>/dev/null | sed 's/^/  LED Class         : /' || true
ls -d /sys/class/powercap/intel-rapl* 2>/dev/null | head -n 3 | sed 's/^/  Intel RAPL        : /' || true
echo "  nvidia-powerd     : $(systemctl is-active nvidia-powerd 2>/dev/null || true)"
echo "  colorful-ccd      : $(systemctl is-active colorful-ccd 2>/dev/null || true)"
echo "============================================================"
