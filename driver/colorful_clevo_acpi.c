// SPDX-License-Identifier: GPL-2.0-only
/*
 * colorful_clevo_acpi.c - Linux Kernel Driver for Colorful / Clevo Control Center 3.0
 *
 * Implements:
 *  1. Native ACPI\CLV0001 _DSM bridge (UUID 93f224e4-fbdc-4bbf-add6-db71bdc0afad)
 *     matching InsydeDCHU.dll + AcpiBridge.sys on Windows.
 *  2. Classic Clevo WMI fallback (ABBC0F6D-8EA1-11D1-00A0-C90629100000 / WMBB)
 *     and WMI Fn event notification (ABBC0F6B-8EA1-11D1-00A0-C90629100000).
 *  3. Misc char device /dev/colorful_clevo with IOCTL + poll()/read() Fn event queue.
 *  4. Native Linux hwmon (CPU/GPU1/GPU2 fan RPM, PWM, EC temps), leds class
 *     (colorful::kbd_backlight), and input_dev (Fn hotkeys).
 *
 * Compatible with Colorful X15 AT 2022 (i5-12500H) and Clevo Control Center 3.0 chassis.
 */

#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/acpi.h>
#include <linux/dmi.h>
#include <linux/hwmon.h>
#include <linux/hwmon-sysfs.h>
#include <linux/init.h>
#include <linux/input.h>
#include <linux/kernel.h>
#include <linux/kfifo.h>
#include <linux/leds.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/platform_device.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/uuid.h>
#include <linux/version.h>
#include <linux/wait.h>
#include <linux/wmi.h>

#include "colorful_clevo_uapi.h"

#define DRIVER_NAME        "colorful_clevo_acpi"
#define DRIVER_VERSION     "1.0.0"
#define API_VERSION        1

#define CLEVO_WMI_METHOD_GUID "ABBC0F6D-8EA1-11D1-00A0-C90629100000"
#define CLEVO_WMI_EVENT_GUID  "ABBC0F6B-8EA1-11D1-00A0-C90629100000"

/* Reverse-engineered from InsydeDCHU.dll (0x18021d238) */
static const guid_t clevo_dchu_dsm_guid = GUID_INIT(
	0x93f224e4, 0xfbdc, 0x4bbf,
	0xad, 0xd6, 0xdb, 0x71, 0xbd, 0xc0, 0xaf, 0xad
);

#define DCHU_CMD_GET_EVENT   1
#define DCHU_CMD_TELEMETRY   12
#define DCHU_CMD_KB_LED      103
#define DCHU_CMD_SYSTEM_CTRL 121

#define EVENT_FIFO_SIZE      64

static bool force_load;
module_param(force_load, bool, 0444);
MODULE_PARM_DESC(force_load, "Load driver even if ACPI CLV0001 / Clevo WMI GUID is absent (diagnostic mode)");

struct colorful_clevo_state {
	struct mutex lock;
	acpi_handle dsm_handle;
	struct acpi_device *dsm_adev;
	bool has_dsm;
	bool has_wmi_method;
	bool has_wmi_events;
	bool has_acpi_events;
	u32 capabilities;

	struct miscdevice miscdev;
	struct device *hwmon_dev;
	struct input_dev *input_dev;
	struct led_classdev kbd_led;
	bool kbd_led_registered;
	bool misc_registered;

	/* Cached keyboard backlight state for leds class */
	u8 kbd_brightness; /* 0..4 */
	u32 kbd_color_rgb; /* 0x00RRGGBB */

	/* Fn hotkey event queue for userspace daemon */
	DECLARE_KFIFO(event_fifo, struct colorful_fn_event, EVENT_FIFO_SIZE);
	spinlock_t event_lock;
	wait_queue_head_t event_wait;
};

static struct colorful_clevo_state *g_state;

/* ============================================================================
 * Core ACPI _DSM and WMI WMBB transport
 * ============================================================================
 */

static int clevo_eval_dsm(struct colorful_clevo_state *st, u32 cmd,
			  const u8 *in_buf, u32 in_len,
			  u8 *out_buf, u32 *out_len, u32 *out_int)
{
	u8 payload[COLORFUL_DCHU_BUF_SIZE];
	union acpi_object arg_buf;
	union acpi_object arg_pkg;
	union acpi_object *res;
	int ret = 0;

	if (!st->has_dsm || !st->dsm_handle)
		return -ENODEV;

	memset(payload, 0, sizeof(payload));
	if (in_buf && in_len > 0) {
		if (in_len > COLORFUL_DCHU_BUF_SIZE)
			in_len = COLORFUL_DCHU_BUF_SIZE;
		memcpy(payload, in_buf, in_len);
	}

	arg_buf.type = ACPI_TYPE_BUFFER;
	arg_buf.buffer.length = COLORFUL_DCHU_BUF_SIZE;
	arg_buf.buffer.pointer = payload;

	arg_pkg.type = ACPI_TYPE_PACKAGE;
	arg_pkg.package.count = 1;
	arg_pkg.package.elements = &arg_buf;

	res = acpi_evaluate_dsm(st->dsm_handle, &clevo_dchu_dsm_guid,
				0, cmd, &arg_pkg);
	if (!res)
		return -EIO;

	if (out_int)
		*out_int = 0;
	if (out_len)
		*out_len = 0;

	if (res->type == ACPI_TYPE_INTEGER) {
		u32 v = (u32)res->integer.value;
		if (v == 0x80000002U) {
			ret = -EOPNOTSUPP;
		} else if (v == 0xFFFFFFFFU) {
			ret = -EIO;
		} else {
			if (out_int)
				*out_int = v;
			if (out_buf) {
				memcpy(out_buf, &v, sizeof(v));
				if (out_len)
					*out_len = sizeof(v);
			}
		}
	} else if (res->type == ACPI_TYPE_BUFFER) {
		u32 copy_len = min_t(u32, res->buffer.length, COLORFUL_DCHU_BUF_SIZE);
		if (out_buf && copy_len > 0)
			memcpy(out_buf, res->buffer.pointer, copy_len);
		if (out_len)
			*out_len = copy_len;
		if (out_int && copy_len >= 4)
			memcpy(out_int, res->buffer.pointer, 4);
	} else if (res->type == ACPI_TYPE_PACKAGE && res->package.count > 0) {
		union acpi_object *elem = &res->package.elements[0];
		if (elem->type == ACPI_TYPE_INTEGER) {
			u32 v = (u32)elem->integer.value;
			if (v == 0x80000002U) {
				ret = -EOPNOTSUPP;
			} else if (v == 0xFFFFFFFFU) {
				ret = -EIO;
			} else {
				if (out_int)
					*out_int = v;
				if (out_buf) {
					memcpy(out_buf, &v, sizeof(v));
					if (out_len)
						*out_len = sizeof(v);
				}
			}
		} else if (elem->type == ACPI_TYPE_BUFFER) {
			u32 copy_len = min_t(u32, elem->buffer.length, COLORFUL_DCHU_BUF_SIZE);
			if (out_buf && copy_len > 0)
				memcpy(out_buf, elem->buffer.pointer, copy_len);
			if (out_len)
				*out_len = copy_len;
			if (out_int && copy_len >= 4)
				memcpy(out_int, elem->buffer.pointer, 4);
		} else {
			ret = -EPROTO;
		}
	} else {
		ret = -EPROTO;
	}

	ACPI_FREE(res);
	return ret;
}

static int clevo_eval_wmi_int(struct colorful_clevo_state *st, u32 cmd,
			      u32 arg, u32 *out_int, u8 *out_buf, u32 *out_len)
{
	struct acpi_buffer in = { sizeof(arg), &arg };
	struct acpi_buffer out = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	acpi_status status;
	int ret = 0;

	if (!st->has_wmi_method)
		return -ENODEV;

	status = wmi_evaluate_method(CLEVO_WMI_METHOD_GUID, 0, cmd, &in, &out);
	if (ACPI_FAILURE(status))
		return -EIO;

	obj = (union acpi_object *)out.pointer;
	if (!obj)
		return 0;

	if (obj->type == ACPI_TYPE_INTEGER) {
		u32 v = (u32)obj->integer.value;
		if (v == 0xFFFFFFFFU) {
			ret = -EIO;
		} else {
			if (out_int)
				*out_int = v;
			if (out_buf) {
				memcpy(out_buf, &v, sizeof(v));
				if (out_len)
					*out_len = sizeof(v);
			}
		}
	} else if (obj->type == ACPI_TYPE_BUFFER) {
		u32 copy_len = min_t(u32, obj->buffer.length, COLORFUL_DCHU_BUF_SIZE);
		if (out_buf && copy_len > 0)
			memcpy(out_buf, obj->buffer.pointer, copy_len);
		if (out_len)
			*out_len = copy_len;
		if (out_int && copy_len >= 4)
			memcpy(out_int, obj->buffer.pointer, 4);
	}

	kfree(obj);
	return ret;
}

static int clevo_dchu_get_int(struct colorful_clevo_state *st, u32 cmd, u32 *out)
{
	int ret = -ENODEV;

	mutex_lock(&st->lock);
	if (st->has_dsm) {
		ret = clevo_eval_dsm(st, cmd, NULL, 0, NULL, NULL, out);
		if (ret == 0 || !st->has_wmi_method) {
			mutex_unlock(&st->lock);
			return ret;
		}
	}
	if (st->has_wmi_method)
		ret = clevo_eval_wmi_int(st, cmd, 0, out, NULL, NULL);
	mutex_unlock(&st->lock);
	return ret;
}

static int clevo_dchu_set_int(struct colorful_clevo_state *st, u32 cmd,
			      u32 arg, u32 *out)
{
	u8 le[4];
	int ret = -ENODEV;

	le[0] = arg & 0xFF;
	le[1] = (arg >> 8) & 0xFF;
	le[2] = (arg >> 16) & 0xFF;
	le[3] = (arg >> 24) & 0xFF;

	mutex_lock(&st->lock);
	if (st->has_dsm) {
		ret = clevo_eval_dsm(st, cmd, le, 4, NULL, NULL, out);
		if (ret == 0 || !st->has_wmi_method) {
			mutex_unlock(&st->lock);
			return ret;
		}
	}
	if (st->has_wmi_method)
		ret = clevo_eval_wmi_int(st, cmd, arg, out, NULL, NULL);
	mutex_unlock(&st->lock);
	return ret;
}

static int clevo_dchu_get_buf(struct colorful_clevo_state *st, u32 cmd,
			      u8 *out_buf, u32 *out_len)
{
	int ret = -ENODEV;

	mutex_lock(&st->lock);
	if (st->has_dsm) {
		ret = clevo_eval_dsm(st, cmd, NULL, 0, out_buf, out_len, NULL);
		if (ret == 0 || !st->has_wmi_method) {
			mutex_unlock(&st->lock);
			return ret;
		}
	}
	if (st->has_wmi_method)
		ret = clevo_eval_wmi_int(st, cmd, 0, NULL, out_buf, out_len);
	mutex_unlock(&st->lock);
	return ret;
}

static int clevo_dchu_set_buf(struct colorful_clevo_state *st, u32 cmd,
			      const u8 *in_buf, u32 in_len,
			      u8 *out_buf, u32 *out_len)
{
	int ret = -ENODEV;

	mutex_lock(&st->lock);
	if (st->has_dsm) {
		ret = clevo_eval_dsm(st, cmd, in_buf, in_len, out_buf, out_len, NULL);
		if (ret == 0 || !st->has_wmi_method) {
			mutex_unlock(&st->lock);
			return ret;
		}
	}
	if (st->has_wmi_method && in_len >= 4) {
		u32 arg = in_buf[0] | ((u32)in_buf[1] << 8) |
			  ((u32)in_buf[2] << 16) | ((u32)in_buf[3] << 24);
		ret = clevo_eval_wmi_int(st, cmd, arg, NULL, out_buf, out_len);
	} else if (!st->has_dsm) {
		ret = -ENODEV;
	}
	mutex_unlock(&st->lock);
	return ret;
}

/* ============================================================================
 * WMI Event Handling (ABBC0F6B -> GetEvent -> kfifo + input_dev)
 * ============================================================================
 */

static void clevo_push_fn_event(struct colorful_clevo_state *st, u32 raw_code)
{
	struct colorful_fn_event ev;
	unsigned long flags;
	unsigned int keycode = 0;

	memset(&ev, 0, sizeof(ev));
	ev.timestamp_ns = ktime_get_boottime_ns();
	ev.raw_code = raw_code;
	ev.event_id = raw_code & 0xFF;
	ev.event_data = (raw_code >> 8) & 0xFF;

	spin_lock_irqsave(&st->event_lock, flags);
	if (kfifo_is_full(&st->event_fifo))
		kfifo_skip(&st->event_fifo);
	kfifo_put(&st->event_fifo, ev);
	spin_unlock_irqrestore(&st->event_lock, flags);
	wake_up_interruptible(&st->event_wait);

	if (!st->input_dev)
		return;

	switch (ev.event_id) {
	case 129: keycode = KEY_KBDILLUMDOWN; break;
	case 130: keycode = KEY_KBDILLUMUP; break;
	case 133: keycode = KEY_RFKILL; break;
	case 138:
	case 158:
	case 159: keycode = KEY_KBDILLUMTOGGLE; break;
	case 89:
	case 149: keycode = KEY_PROG1; break;        /* Launch Control Center */
	case 246:
	case 247: keycode = KEY_CAMERA; break;
	case 252:
	case 253:
	case 93:  keycode = KEY_TOUCHPAD_TOGGLE; break;
	case 143: keycode = KEY_PROG2; break;        /* Fan Max */
	case 58:  keycode = KEY_PROG3; break;        /* Fan Turbo */
	case 123: keycode = KEY_PROG4; break;        /* Flexikey toggle */
	default:  break;
	}

	if (keycode) {
		input_report_key(st->input_dev, keycode, 1);
		input_sync(st->input_dev);
		input_report_key(st->input_dev, keycode, 0);
		input_sync(st->input_dev);
	}
}

#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 12, 0)
static void clevo_wmi_notify(union acpi_object *obj, void *context)
#else
static void clevo_wmi_notify(u32 value, void *context)
#endif
{
	struct colorful_clevo_state *st = context;
	u32 event_val = 0;

	if (!st)
		return;

	if (clevo_dchu_get_int(st, DCHU_CMD_GET_EVENT, &event_val) == 0 && event_val != 0)
		clevo_push_fn_event(st, event_val);
}

static void clevo_acpi_notify(acpi_handle handle, u32 event, void *context)
{
	struct colorful_clevo_state *st = context;
	u32 event_val = 0;

	if (!st)
		return;

	if (clevo_dchu_get_int(st, DCHU_CMD_GET_EVENT, &event_val) == 0 && event_val != 0)
		clevo_push_fn_event(st, event_val);
	else if (event != 0 && event != 0x80)
		clevo_push_fn_event(st, event);
}

/* ============================================================================
 * hwmon Subsystem (Block 12 Telemetry: CPU/GPU1/GPU2 Fan RPM, PWM, Temp)
 * ============================================================================
 */

static u32 clevo_raw_to_rpm(u16 raw)
{
	if (raw == 0 || raw == 0xFFFF)
		return 0;
	/* Standard Clevo EC tachometer conversion: 2156220 / period */
	if (raw < 200)
		return 0;
	return 2156220U / raw;
}

static umode_t clevo_hwmon_is_visible(const void *drvdata,
				      enum hwmon_sensor_types type,
				      u32 attr, int channel)
{
	switch (type) {
	case hwmon_temp:
		if (attr == hwmon_temp_input && channel < 3)
			return 0444;
		if (attr == hwmon_temp_label && channel < 3)
			return 0444;
		break;
	case hwmon_fan:
		if (attr == hwmon_fan_input && channel < 3)
			return 0444;
		if (attr == hwmon_fan_label && channel < 3)
			return 0444;
		break;
	case hwmon_pwm:
		if (attr == hwmon_pwm_input && channel < 3)
			return 0444;
		break;
	default:
		break;
	}
	return 0;
}

static int clevo_hwmon_read(struct device *dev, enum hwmon_sensor_types type,
			    u32 attr, int channel, long *val)
{
	struct colorful_clevo_state *st = dev_get_drvdata(dev);
	u8 buf[COLORFUL_DCHU_BUF_SIZE];
	u32 len = 0;
	int ret;

	memset(buf, 0, sizeof(buf));
	ret = clevo_dchu_get_buf(st, DCHU_CMD_TELEMETRY, buf, &len);
	if (ret < 0 || len < 25)
		return ret < 0 ? ret : -EIO;

	switch (type) {
	case hwmon_temp:
		if (channel == 0)
			*val = (long)buf[18] * 1000L;
		else if (channel == 1)
			*val = (long)buf[21] * 1000L;
		else if (channel == 2)
			*val = (long)buf[24] * 1000L;
		else
			return -EINVAL;
		return 0;
	case hwmon_fan: {
		u16 raw = 0;
		if (channel == 0)
			raw = ((u16)buf[2] << 8) | buf[3];
		else if (channel == 1)
			raw = ((u16)buf[4] << 8) | buf[5];
		else if (channel == 2)
			raw = ((u16)buf[6] << 8) | buf[7];
		else
			return -EINVAL;
		*val = clevo_raw_to_rpm(raw);
		return 0;
	}
	case hwmon_pwm:
		if (channel == 0)
			*val = buf[16];
		else if (channel == 1)
			*val = buf[19];
		else if (channel == 2)
			*val = buf[22];
		else
			return -EINVAL;
		return 0;
	default:
		return -EOPNOTSUPP;
	}
}

static const char *const clevo_temp_labels[] = { "CPU EC", "GPU1 EC", "GPU2 EC" };
static const char *const clevo_fan_labels[]  = { "CPU Fan", "GPU1 Fan", "GPU2 Fan" };

static int clevo_hwmon_read_string(struct device *dev, enum hwmon_sensor_types type,
				   u32 attr, int channel, const char **str)
{
	if (type == hwmon_temp && attr == hwmon_temp_label && channel < 3) {
		*str = clevo_temp_labels[channel];
		return 0;
	}
	if (type == hwmon_fan && attr == hwmon_fan_label && channel < 3) {
		*str = clevo_fan_labels[channel];
		return 0;
	}
	return -EOPNOTSUPP;
}

static const struct hwmon_channel_info *const clevo_hwmon_info[] = {
	HWMON_CHANNEL_INFO(temp,
			   HWMON_T_INPUT | HWMON_T_LABEL,
			   HWMON_T_INPUT | HWMON_T_LABEL,
			   HWMON_T_INPUT | HWMON_T_LABEL),
	HWMON_CHANNEL_INFO(fan,
			   HWMON_F_INPUT | HWMON_F_LABEL,
			   HWMON_F_INPUT | HWMON_F_LABEL,
			   HWMON_F_INPUT | HWMON_F_LABEL),
	HWMON_CHANNEL_INFO(pwm,
			   HWMON_PWM_INPUT,
			   HWMON_PWM_INPUT,
			   HWMON_PWM_INPUT),
	NULL
};

static const struct hwmon_ops clevo_hwmon_ops = {
	.is_visible = clevo_hwmon_is_visible,
	.read = clevo_hwmon_read,
	.read_string = clevo_hwmon_read_string,
};

static const struct hwmon_chip_info clevo_hwmon_chip_info = {
	.ops = &clevo_hwmon_ops,
	.info = clevo_hwmon_info,
};

/* ============================================================================
 * leds Class Subsystem (colorful::kbd_backlight -> WMI CMD 103 / 0x67)
 * ============================================================================
 */

static int clevo_kbd_brightness_set(struct led_classdev *cdev,
				    enum led_brightness brightness)
{
	struct colorful_clevo_state *st = container_of(cdev, struct colorful_clevo_state, kbd_led);
	static const u8 levels[5] = { 0, 47, 95, 143, 191 };
	u8 lvl = min_t(u8, (u8)brightness, 4);
	u32 cmd_val;
	int ret;

	st->kbd_brightness = lvl;
	if (lvl == 0) {
		/* Turn keyboard LED off (0xE0000000) */
		ret = clevo_dchu_set_int(st, DCHU_CMD_KB_LED, 0xE0000000U, NULL);
	} else {
		/* Enable master (bit 14) + all zones (0xE007F007) then set brightness */
		clevo_dchu_set_int(st, DCHU_CMD_KB_LED, 0xE007F007U, NULL);
		cmd_val = 0xF4000000U | levels[lvl];
		ret = clevo_dchu_set_int(st, DCHU_CMD_KB_LED, cmd_val, NULL);
	}
	return ret;
}

static enum led_brightness clevo_kbd_brightness_get(struct led_classdev *cdev)
{
	struct colorful_clevo_state *st = container_of(cdev, struct colorful_clevo_state, kbd_led);
	return st->kbd_brightness;
}

/* ============================================================================
 * Misc Char Device (/dev/colorful_clevo) - IOCTL + poll()/read() Events
 * ============================================================================
 */

static long clevo_misc_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct colorful_clevo_state *st = g_state;
	void __user *uarg = (void __user *)arg;

	if (!st)
		return -ENODEV;

	switch (cmd) {
	case COLORFUL_IOC_GET_INFO: {
		struct colorful_driver_info info;
		const char *s;

		memset(&info, 0, sizeof(info));
		info.api_version = API_VERSION;
		info.capabilities = st->capabilities;
		s = dmi_get_system_info(DMI_SYS_VENDOR);
		if (s) strscpy(info.dmi_vendor, s, sizeof(info.dmi_vendor));
		s = dmi_get_system_info(DMI_PRODUCT_NAME);
		if (s) strscpy(info.dmi_product, s, sizeof(info.dmi_product));
		s = dmi_get_system_info(DMI_BOARD_NAME);
		if (s) strscpy(info.dmi_board, s, sizeof(info.dmi_board));
		s = dmi_get_system_info(DMI_BIOS_VERSION);
		if (s) strscpy(info.dmi_bios_version, s, sizeof(info.dmi_bios_version));

		if (copy_to_user(uarg, &info, sizeof(info)))
			return -EFAULT;
		return 0;
	}

	case COLORFUL_IOC_GET_INT: {
		struct colorful_dchu_int_req req;
		int ret;

		if (copy_from_user(&req, uarg, sizeof(req)))
			return -EFAULT;
		ret = clevo_dchu_get_int(st, req.command, &req.out_data);
		req.status = (u32)(ret < 0 ? -ret : 0);
		if (copy_to_user(uarg, &req, sizeof(req)))
			return -EFAULT;
		return ret;
	}

	case COLORFUL_IOC_SET_INT: {
		struct colorful_dchu_int_req req;
		int ret;

		if (!capable(CAP_SYS_ADMIN))
			return -EPERM;
		if (copy_from_user(&req, uarg, sizeof(req)))
			return -EFAULT;
		ret = clevo_dchu_set_int(st, req.command, req.in_data, &req.out_data);
		if (ret == 0 && req.command == DCHU_CMD_KB_LED) {
			u8 sub = (req.in_data >> 24) & 0xFF;
			if (sub == 0xF4) {
				u8 raw = req.in_data & 0xFF;
				st->kbd_brightness = raw == 0 ? 0 :
						     raw <= 47 ? 1 :
						     raw <= 95 ? 2 :
						     raw <= 143 ? 3 : 4;
			} else if (sub == 0xE0 && ((req.in_data >> 14) & 0x1F) == 0) {
				st->kbd_brightness = 0;
			}
		}
		req.status = (u32)(ret < 0 ? -ret : 0);
		if (copy_to_user(uarg, &req, sizeof(req)))
			return -EFAULT;
		return ret;
	}

	case COLORFUL_IOC_GET_BUF: {
		struct colorful_dchu_buf_req *req;
		int ret;

		req = kzalloc(sizeof(*req), GFP_KERNEL);
		if (!req)
			return -ENOMEM;
		if (copy_from_user(req, uarg, sizeof(*req))) {
			kfree(req);
			return -EFAULT;
		}
		ret = clevo_dchu_get_buf(st, req->command, req->out_buf, &req->out_len);
		req->status = (u32)(ret < 0 ? -ret : 0);
		if (copy_to_user(uarg, req, sizeof(*req))) {
			kfree(req);
			return -EFAULT;
		}
		kfree(req);
		return ret;
	}

	case COLORFUL_IOC_SET_BUF:
	case COLORFUL_IOC_SET_BUF_EX: {
		struct colorful_dchu_buf_req *req;
		int ret;

		if (!capable(CAP_SYS_ADMIN))
			return -EPERM;
		req = kzalloc(sizeof(*req), GFP_KERNEL);
		if (!req)
			return -ENOMEM;
		if (copy_from_user(req, uarg, sizeof(*req))) {
			kfree(req);
			return -EFAULT;
		}
		ret = clevo_dchu_set_buf(st, req->command,
					 req->in_buf, req->in_len,
					 req->out_buf, &req->out_len);
		req->status = (u32)(ret < 0 ? -ret : 0);
		if (copy_to_user(uarg, req, sizeof(*req))) {
			kfree(req);
			return -EFAULT;
		}
		kfree(req);
		return ret;
	}

	default:
		return -ENOTTY;
	}
}

static ssize_t clevo_misc_read(struct file *file, char __user *buf,
			       size_t count, loff_t *ppos)
{
	struct colorful_clevo_state *st = g_state;
	struct colorful_fn_event ev;
	unsigned long flags;
	bool got;

	if (!st || count < sizeof(ev))
		return -EINVAL;

	if (kfifo_is_empty(&st->event_fifo)) {
		if (file->f_flags & O_NONBLOCK)
			return -EAGAIN;
		if (wait_event_interruptible(st->event_wait, !kfifo_is_empty(&st->event_fifo)))
			return -ERESTARTSYS;
	}

	spin_lock_irqsave(&st->event_lock, flags);
	got = kfifo_get(&st->event_fifo, &ev);
	spin_unlock_irqrestore(&st->event_lock, flags);

	if (!got)
		return -EAGAIN;
	if (copy_to_user(buf, &ev, sizeof(ev)))
		return -EFAULT;
	return sizeof(ev);
}

static __poll_t clevo_misc_poll(struct file *file, poll_table *wait)
{
	struct colorful_clevo_state *st = g_state;
	__poll_t mask = 0;

	if (!st)
		return EPOLLERR;

	poll_wait(file, &st->event_wait, wait);
	if (!kfifo_is_empty(&st->event_fifo))
		mask |= EPOLLIN | EPOLLRDNORM;
	return mask;
}

static const struct file_operations clevo_misc_fops = {
	.owner          = THIS_MODULE,
	.unlocked_ioctl = clevo_misc_ioctl,
	.compat_ioctl   = clevo_misc_ioctl,
	.read           = clevo_misc_read,
	.poll           = clevo_misc_poll,
};

/* ============================================================================
 * ACPI Platform Driver Binding (ACPI\CLV0001) + Module Lifecycle
 * ============================================================================
 */

static acpi_status clevo_find_clv0001_cb(acpi_handle handle, u32 level,
					 void *context, void **retval)
{
	acpi_handle *found = context;
	*found = handle;
	return AE_CTRL_TERMINATE;
}

static int clevo_init_subsystems(struct colorful_clevo_state *st, struct device *parent)
{
	int ret;

	/* Register /dev/colorful_clevo */
	st->miscdev.minor = MISC_DYNAMIC_MINOR;
	st->miscdev.name = COLORFUL_CLEVO_DEV_NAME;
	st->miscdev.fops = &clevo_misc_fops;
	st->miscdev.mode = 0600;
	ret = misc_register(&st->miscdev);
	if (ret) {
		pr_err("failed to register misc device: %d\n", ret);
		return ret;
	}
	st->misc_registered = true;

	/* Register input device for Fn hotkeys */
	st->input_dev = input_allocate_device();
	if (st->input_dev) {
		st->input_dev->name = "Colorful Clevo Fn Hotkeys";
		st->input_dev->phys = "colorful_clevo/input0";
		st->input_dev->id.bustype = BUS_HOST;
		set_bit(EV_KEY, st->input_dev->evbit);
		set_bit(KEY_KBDILLUMDOWN, st->input_dev->keybit);
		set_bit(KEY_KBDILLUMUP, st->input_dev->keybit);
		set_bit(KEY_KBDILLUMTOGGLE, st->input_dev->keybit);
		set_bit(KEY_RFKILL, st->input_dev->keybit);
		set_bit(KEY_CAMERA, st->input_dev->keybit);
		set_bit(KEY_TOUCHPAD_TOGGLE, st->input_dev->keybit);
		set_bit(KEY_PROG1, st->input_dev->keybit);
		set_bit(KEY_PROG2, st->input_dev->keybit);
		set_bit(KEY_PROG3, st->input_dev->keybit);
		set_bit(KEY_PROG4, st->input_dev->keybit);
		if (input_register_device(st->input_dev)) {
			input_free_device(st->input_dev);
			st->input_dev = NULL;
		}
	}

	/* Register hwmon if hardware channel is active */
	if (st->has_dsm || st->has_wmi_method) {
		st->hwmon_dev = hwmon_device_register_with_info(parent ? parent : st->miscdev.this_device,
								"colorful_clevo", st,
								&clevo_hwmon_chip_info, NULL);
		if (IS_ERR(st->hwmon_dev)) {
			pr_warn("hwmon registration failed: %ld\n", PTR_ERR(st->hwmon_dev));
			st->hwmon_dev = NULL;
		} else {
			st->capabilities |= COLORFUL_CAP_HWMON;
		}

		/* Register keyboard backlight LED class */
		st->kbd_led.name = "colorful::kbd_backlight";
		st->kbd_led.max_brightness = 4;
		st->kbd_led.brightness_set_blocking = clevo_kbd_brightness_set;
		st->kbd_led.brightness_get = clevo_kbd_brightness_get;
		st->kbd_led.flags = LED_BRIGHT_HW_CHANGED;
		if (led_classdev_register(parent ? parent : st->miscdev.this_device, &st->kbd_led) == 0) {
			st->kbd_led_registered = true;
			st->capabilities |= COLORFUL_CAP_LEDS;
		}
	}

	/* Subscribe to native ACPI\CLV0001 (DCHU) Fn hotkey notifications */
	if (st->has_dsm && st->dsm_handle) {
		struct acpi_device *adev = acpi_fetch_acpi_dev(st->dsm_handle);
		if (adev && acpi_dev_install_notify_handler(adev, ACPI_ALL_NOTIFY,
							    clevo_acpi_notify, st) == 0) {
			st->dsm_adev = adev;
			st->has_acpi_events = true;
			st->capabilities |= COLORFUL_CAP_WMI_EVENTS;
			pr_info("subscribed to ACPI\\CLV0001 hotkey notifications\n");
		}
	}

	/* Subscribe to WMI Fn hotkey events if present */
	if (wmi_has_guid(CLEVO_WMI_EVENT_GUID)) {
		acpi_status status = wmi_install_notify_handler(CLEVO_WMI_EVENT_GUID,
								clevo_wmi_notify, st);
		if (ACPI_SUCCESS(status)) {
			st->has_wmi_events = true;
			st->capabilities |= COLORFUL_CAP_WMI_EVENTS;
		}
	}

	return 0;
}

static int __init colorful_clevo_init(void)
{
	struct colorful_clevo_state *st;
	acpi_handle found_handle = NULL;
	int ret;

	st = kzalloc(sizeof(*st), GFP_KERNEL);
	if (!st)
		return -ENOMEM;

	mutex_init(&st->lock);
	spin_lock_init(&st->event_lock);
	init_waitqueue_head(&st->event_wait);
	INIT_KFIFO(st->event_fifo);

	/* 1. Locate ACPI\CLV0001 device handle for native _DSM bridge */
	acpi_get_devices("CLV0001", clevo_find_clv0001_cb, &found_handle, NULL);
	if (found_handle) {
		st->dsm_handle = found_handle;
		st->has_dsm = true;
		st->capabilities |= COLORFUL_CAP_ACPI_DSM;
		pr_info("bound native ACPI\\CLV0001 _DSM bridge\n");
	}

	/* 2. Detect Clevo WMI WMBB fallback */
	if (wmi_has_guid(CLEVO_WMI_METHOD_GUID)) {
		st->has_wmi_method = true;
		st->capabilities |= COLORFUL_CAP_WMI_WMBB;
		pr_info("detected Clevo WMI method GUID %s\n", CLEVO_WMI_METHOD_GUID);
	}

	if (!st->has_dsm && !st->has_wmi_method && !force_load) {
		pr_info("no ACPI\\CLV0001 or Clevo WMI GUID detected (use force_load=1 for diagnostic mode)\n");
		kfree(st);
		return -ENODEV;
	}

	g_state = st;
	ret = clevo_init_subsystems(st, NULL);
	if (ret) {
		g_state = NULL;
		kfree(st);
		return ret;
	}

	pr_info("loaded v%s (caps=0x%x, product=%s)\n",
		DRIVER_VERSION, st->capabilities,
		dmi_get_system_info(DMI_PRODUCT_NAME) ?: "unknown");
	return 0;
}

static void __exit colorful_clevo_exit(void)
{
	struct colorful_clevo_state *st = g_state;

	if (!st)
		return;

	if (st->has_acpi_events && st->dsm_adev)
		acpi_dev_remove_notify_handler(st->dsm_adev, ACPI_ALL_NOTIFY, clevo_acpi_notify);
	if (st->has_wmi_events)
		wmi_remove_notify_handler(CLEVO_WMI_EVENT_GUID);
	if (st->kbd_led_registered)
		led_classdev_unregister(&st->kbd_led);
	if (st->hwmon_dev)
		hwmon_device_unregister(st->hwmon_dev);
	if (st->input_dev)
		input_unregister_device(st->input_dev);
	if (st->misc_registered)
		misc_deregister(&st->miscdev);

	g_state = NULL;
	kfree(st);
	pr_info("unloaded\n");
}

module_init(colorful_clevo_init);
module_exit(colorful_clevo_exit);

MODULE_AUTHOR("Colorful Linux Community");
MODULE_DESCRIPTION("Colorful / Clevo Control Center 3.0 ACPI _DSM & WMI Driver");
MODULE_LICENSE("GPL");
MODULE_VERSION(DRIVER_VERSION);
MODULE_ALIAS("acpi*:CLV0001:*");
MODULE_ALIAS("wmi:" CLEVO_WMI_METHOD_GUID);
MODULE_ALIAS("wmi:" CLEVO_WMI_EVENT_GUID);
