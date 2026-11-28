#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
PKG_NAME="colorful-control-center"
VERSION="1.2.0"
DKMS_VERSION="1.0.0"
ARCH="amd64"
STAGE="$ROOT_DIR/dist/deb_stage/${PKG_NAME}_${VERSION}_${ARCH}"
OUT_DEB="$ROOT_DIR/dist/${PKG_NAME}_${VERSION}_${ARCH}.deb"

echo "=== Staging Debian package: $OUT_DEB ==="
rm -rf "$STAGE"
mkdir -p \
  "$STAGE/DEBIAN" \
  "$STAGE/usr/bin" \
  "$STAGE/usr/src/colorful-clevo-acpi-${DKMS_VERSION}" \
  "$STAGE/usr/lib/systemd/system" \
  "$STAGE/usr/share/polkit-1/actions" \
  "$STAGE/etc/dbus-1/system.d" \
  "$STAGE/etc/udev/rules.d" \
  "$STAGE/etc/modules-load.d" \
  "$STAGE/usr/share/applications" \
  "$STAGE/etc/xdg/autostart" \
  "$STAGE/usr/share/icons/hicolor/256x256/apps" \
  "$STAGE/usr/share/doc/${PKG_NAME}"

# 1. Binaries
install -m 0755 "$ROOT_DIR/target/release/colorful-ccd" "$STAGE/usr/bin/colorful-ccd"
install -m 0755 "$ROOT_DIR/target/release/colorful-cc-ctl" "$STAGE/usr/bin/colorful-cc-ctl"
install -m 0755 "$ROOT_DIR/gui/src-tauri/target/release/colorful-control-center" "$STAGE/usr/bin/colorful-control-center"

# 2. DKMS kernel driver clean source (directory version must match driver/dkms.conf PACKAGE_VERSION)
install -m 0644 "$ROOT_DIR/driver/colorful_clevo_acpi.c" "$STAGE/usr/src/colorful-clevo-acpi-${DKMS_VERSION}/"
install -m 0644 "$ROOT_DIR/driver/colorful_clevo_uapi.h" "$STAGE/usr/src/colorful-clevo-acpi-${DKMS_VERSION}/"
install -m 0644 "$ROOT_DIR/driver/Makefile" "$STAGE/usr/src/colorful-clevo-acpi-${DKMS_VERSION}/"
install -m 0644 "$ROOT_DIR/driver/dkms.conf" "$STAGE/usr/src/colorful-clevo-acpi-${DKMS_VERSION}/"

# 3. System integration files
install -m 0644 "$ROOT_DIR/packaging/systemd/colorful-ccd.service" "$STAGE/usr/lib/systemd/system/"
install -m 0644 "$ROOT_DIR/packaging/polkit/com.colorful.controlcenter.policy" "$STAGE/usr/share/polkit-1/actions/com.colorful.controlcenter.policy"
install -m 0644 "$ROOT_DIR/packaging/dbus/com.colorful.ControlCenter.conf" "$STAGE/etc/dbus-1/system.d/"
install -m 0644 "$ROOT_DIR/packaging/udev/99-colorful-clevo.rules" "$STAGE/etc/udev/rules.d/"
printf "colorful_clevo_acpi\nuinput\n" > "$STAGE/etc/modules-load.d/colorful-clevo.conf"
install -m 0644 "$ROOT_DIR/packaging/desktop/colorful-control-center.desktop" "$STAGE/usr/share/applications/"
install -m 0644 "$ROOT_DIR/packaging/desktop/colorful-control-center-autostart.desktop" "$STAGE/etc/xdg/autostart/colorful-control-center.desktop"
install -m 0644 "$ROOT_DIR/gui/src-tauri/icons/icon.png" "$STAGE/usr/share/icons/hicolor/256x256/apps/colorful-control-center.png"
install -m 0644 "$ROOT_DIR/README.md" "$STAGE/usr/share/doc/${PKG_NAME}/"
install -m 0644 "$ROOT_DIR/docs/PROTOCOL.md" "$STAGE/usr/share/doc/${PKG_NAME}/"
install -m 0755 "$ROOT_DIR/scripts/probe-hardware.sh" "$STAGE/usr/bin/colorful-cc-probe"

# 4. DEBIAN control metadata & lifecycle scripts
cat > "$STAGE/DEBIAN/control" <<EOF
Package: ${PKG_NAME}
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${ARCH}
Maintainer: yuwensikuong-netizen <230296116+yuwensikuong-netizen@users.noreply.github.com>
Depends: dkms, libwebkit2gtk-4.1-0, libgtk-3-0t64 | libgtk-3-0, libayatana-appindicator3-1, rfkill, systemd, x11-xserver-utils, xinput, kmod, polkitd | policykit-1
Recommends: linux-headers-generic, libnotify-bin
Description: Colorful / Clevo Control Center 3.0 for Linux (DKMS + Daemon + Tauri v2 GUI)
 Complete Linux port of Colorful Control Center 3.0 (v3.77) supporting Colorful
 X15 AT 2022 and Clevo ODM laptops. Includes ACPI CLV0001 _DSM + WMI DKMS kernel
 module, systemd hardware daemon, CLI, and Tauri v2 + Vue 3 desktop UI covering
 all 9 modules: Power Modes, GPU MUX, 4-Point Fan Curves & Anti-Dust, RGB LED
 Keyboard/Lightbar, FlexiCharger Battery Health/Calibration, Energy Save, Fn OSD,
 Flexikey evdev/uinput Macros & Heatmap, CPU RAPL/MSR Tuning, and NVIDIA GPU OC.
EOF

cat > "$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
DKMS_NAME="colorful-clevo-acpi"
DKMS_VER="1.0.0"

# Gently terminate running GUI instances so upgraded binary starts cleanly without stale tray icons.
# Use -f with exact binary boundary because Linux /proc/<pid>/comm truncates names at 15 chars.
if command -v pkill >/dev/null 2>&1; then
    pkill -TERM -f '(^|/)colorful-control-center([[:space:]]|$)' >/dev/null 2>&1 || true
fi

systemctl stop colorful-ccd.service >/dev/null 2>&1 || true
rmmod colorful_clevo_acpi >/dev/null 2>&1 || true

if command -v dkms >/dev/null 2>&1; then
    dkms remove -m "$DKMS_NAME" -v "$DKMS_VER" --all >/dev/null 2>&1 || true
    dkms add -m "$DKMS_NAME" -v "$DKMS_VER" >/dev/null 2>&1 || true
    dkms build -m "$DKMS_NAME" -v "$DKMS_VER" --force || echo "WARN: DKMS build skipped (install linux-headers-$(uname -r) and re-run: sudo dkms autoinstall)"
    dkms install -m "$DKMS_NAME" -v "$DKMS_VER" --force || true
fi

if [ -f /etc/systemd/system/colorful-ccd.service ] && [ ! -L /etc/systemd/system/colorful-ccd.service ]; then
    rm -f /etc/systemd/system/colorful-ccd.service
fi

modprobe colorful_clevo_acpi >/dev/null 2>&1 || true
modprobe uinput >/dev/null 2>&1 || true
udevadm control --reload-rules >/dev/null 2>&1 || true
udevadm trigger >/dev/null 2>&1 || true
systemctl daemon-reload >/dev/null 2>&1 || true
systemctl reload dbus >/dev/null 2>&1 || true
systemctl reload polkit >/dev/null 2>&1 || true
systemctl reenable colorful-ccd.service >/dev/null 2>&1 || true
systemctl enable --now colorful-ccd.service >/dev/null 2>&1 || true
systemctl restart colorful-ccd.service >/dev/null 2>&1 || true
exit 0
EOF

cat > "$STAGE/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
case "${1:-}" in
    remove|deconfigure)
        if command -v pkill >/dev/null 2>&1; then
            pkill -TERM -f '(^|/)colorful-control-center([[:space:]]|$)' >/dev/null 2>&1 || true
        fi
        systemctl disable --now colorful-ccd.service >/dev/null 2>&1 || true
        rmmod colorful_clevo_acpi >/dev/null 2>&1 || true
        if command -v dkms >/dev/null 2>&1; then
            dkms remove -m colorful-clevo-acpi -v 1.0.0 --all >/dev/null 2>&1 || true
        fi
        ;;
    upgrade|failed-upgrade)
        ;;
esac
exit 0
EOF

chmod 0755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/prerm"

dpkg-deb --build --root-owner-group "$STAGE" "$OUT_DEB"
ls -lh "$OUT_DEB"
echo "=== Debian package built successfully ==="
