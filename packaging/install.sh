#!/usr/bin/env bash
# Universal Linux Installer for Colorful Control Center 3.0 (Ubuntu / Debian / Deepin / Arch / CachyOS / Fedora)
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="1.1.1"
DKMS_VERSION="1.0.0"

if [[ $EUID -ne 0 ]]; then
  echo "请使用 sudo 运行安装脚本: sudo bash $0"
  exit 1
fi

echo "================================================================"
echo " 七彩虹笔记本控制中心 Linux 完整移植版 v${VERSION} 一键安装"
echo "================================================================"

# Build binaries if not already prebuilt
if [[ ! -x "$ROOT_DIR/target/release/colorful-ccd" ]] || [[ ! -x "$ROOT_DIR/gui/src-tauri/target/release/colorful-control-center" ]]; then
  echo "[1/5] 检测到尚未编译二进制，正在执行编译..."
  SUDO_INVOKER="${SUDO_USER:-root}"
  su - "$SUDO_INVOKER" -c "cd '$ROOT_DIR' && cargo build --release --workspace"
  su - "$SUDO_INVOKER" -c "cd '$ROOT_DIR/gui' && npm install --no-audit --no-fund && (node node_modules/esbuild/install.js || true) && npm run build"
  su - "$SUDO_INVOKER" -c "cd '$ROOT_DIR/gui/src-tauri' && cargo build --release"
else
  echo "[1/5] 发现预编译二进制，直接安装..."
fi

echo "[2/5] 安装内核驱动源码并注册 DKMS (colorful-clevo-acpi v${DKMS_VERSION})..."
DKMS_DIR="/usr/src/colorful-clevo-acpi-${DKMS_VERSION}"
rm -rf "$DKMS_DIR"
mkdir -p "$DKMS_DIR"
install -m 0644 "$ROOT_DIR/driver/colorful_clevo_acpi.c" "$DKMS_DIR/"
install -m 0644 "$ROOT_DIR/driver/colorful_clevo_uapi.h" "$DKMS_DIR/"
install -m 0644 "$ROOT_DIR/driver/Makefile" "$DKMS_DIR/"
install -m 0644 "$ROOT_DIR/driver/dkms.conf" "$DKMS_DIR/"

if command -v dkms >/dev/null 2>&1; then
  dkms remove -m colorful-clevo-acpi -v "${DKMS_VERSION}" --all >/dev/null 2>&1 || true
  dkms add -m colorful-clevo-acpi -v "${DKMS_VERSION}"
  if dkms build -m colorful-clevo-acpi -v "${DKMS_VERSION}" && dkms install -m colorful-clevo-acpi -v "${DKMS_VERSION}"; then
    echo "  -> DKMS 内核驱动编译并安装成功!"
  else
    echo "  -> 警告: DKMS 编译失败，请确保已安装当前内核头文件 (linux-headers-$(uname -r)) 后运行: sudo dkms autoinstall"
  fi
else
  echo "  -> 未检测到 dkms，尝试直接编译安装内核模块..."
  make -C "$DKMS_DIR" install || echo "  -> 警告: 内核模块编译失败，守护进程将先以只读/模拟模式运行"
fi

echo "[3/5] 安装守护进程、CLI 与 Tauri v2 桌面应用..."
install -m 0755 "$ROOT_DIR/target/release/colorful-ccd" /usr/bin/colorful-ccd
install -m 0755 "$ROOT_DIR/target/release/colorful-cc-ctl" /usr/bin/colorful-cc-ctl
install -m 0755 "$ROOT_DIR/gui/src-tauri/target/release/colorful-control-center" /usr/bin/colorful-control-center
install -m 0755 "$ROOT_DIR/scripts/probe-hardware.sh" /usr/bin/colorful-cc-probe

echo "[4/5] 安装 systemd 服务、D-Bus 策略、udev 规则与桌面图标..."
install -Dm644 "$ROOT_DIR/packaging/systemd/colorful-ccd.service" /etc/systemd/system/colorful-ccd.service
install -Dm644 "$ROOT_DIR/packaging/dbus/com.colorful.ControlCenter.conf" /etc/dbus-1/system.d/com.colorful.ControlCenter.conf
install -Dm644 "$ROOT_DIR/packaging/udev/99-colorful-clevo.rules" /etc/udev/rules.d/99-colorful-clevo.rules
install -Dm644 "$ROOT_DIR/packaging/desktop/colorful-control-center.desktop" /usr/share/applications/colorful-control-center.desktop
install -Dm644 "$ROOT_DIR/gui/src-tauri/icons/icon.png" /usr/share/icons/hicolor/256x256/apps/colorful-control-center.png
printf "colorful_clevo_acpi\nuinput\n" > /etc/modules-load.d/colorful-clevo.conf

echo "[5/5] 加载驱动并启动 colorful-ccd 后台服务..."
modprobe colorful_clevo_acpi >/dev/null 2>&1 || true
modprobe uinput >/dev/null 2>&1 || true
udevadm control --reload-rules >/dev/null 2>&1 || true
udevadm trigger >/dev/null 2>&1 || true
systemctl daemon-reload
systemctl reload dbus >/dev/null 2>&1 || true
systemctl enable --now colorful-ccd.service

echo ""
echo "================================================================"
echo " 安装完成！"
echo "  • 启动桌面端: colorful-control-center (或在应用菜单搜索「七彩虹控制中心」)"
echo "  • 命令行控制: colorful-cc-ctl status"
echo "  • 硬件自检  : colorful-cc-probe"
echo "================================================================"
