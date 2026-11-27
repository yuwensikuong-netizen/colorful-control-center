/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
/*
 * Colorful / Clevo ACPI DCHU & WMI Driver UAPI
 * Shared header between kernel module (colorful_clevo_acpi.c) and userspace daemon (colorful-ccd).
 */
#ifndef _UAPI_COLORFUL_CLEVO_H
#define _UAPI_COLORFUL_CLEVO_H

#ifdef __KERNEL__
#include <linux/ioctl.h>
#include <linux/types.h>
#else
#include <sys/ioctl.h>
#include <stdint.h>
typedef uint8_t  __u8;
typedef uint16_t __u16;
typedef uint32_t __u32;
typedef uint64_t __u64;
#endif

#define COLORFUL_CLEVO_DEV_NAME  "colorful_clevo"
#define COLORFUL_CLEVO_DEV_PATH  "/dev/colorful_clevo"
#define COLORFUL_CLEVO_MAGIC     'C'
#define COLORFUL_DCHU_BUF_SIZE   256

/* Capability flags reported by COLORFUL_IOC_GET_INFO */
#define COLORFUL_CAP_ACPI_DSM    (1U << 0)  /* Native ACPI\CLV0001 _DSM bridge active */
#define COLORFUL_CAP_WMI_WMBB    (1U << 1)  /* Legacy WMI ABBC0F6D WMBB fallback active */
#define COLORFUL_CAP_WMI_EVENTS  (1U << 2)  /* WMI ABBC0F6B Fn event notifier active */
#define COLORFUL_CAP_HWMON       (1U << 3)  /* hwmon telemetry registered */
#define COLORFUL_CAP_LEDS        (1U << 4)  /* leds class registered */

struct colorful_dchu_int_req {
	__u32 command;
	__u32 in_data;
	__u32 out_data;
	__u32 status;
};

struct colorful_dchu_buf_req {
	__u32 command;
	__u32 in_len;
	__u32 out_len;
	__u32 status;
	__u8  in_buf[COLORFUL_DCHU_BUF_SIZE];
	__u8  out_buf[COLORFUL_DCHU_BUF_SIZE];
};

struct colorful_driver_info {
	__u32 api_version;
	__u32 capabilities;
	char  dmi_vendor[64];
	char  dmi_product[64];
	char  dmi_board[64];
	char  dmi_bios_version[32];
};

struct colorful_fn_event {
	__u64 timestamp_ns;
	__u32 raw_code;     /* Raw 32-bit WMI GetEvent return value */
	__u8  event_id;     /* raw_code & 0xFF */
	__u8  event_data;   /* (raw_code >> 8) & 0xFF */
	__u16 reserved;
};

#define COLORFUL_IOC_GET_INFO     _IOR(COLORFUL_CLEVO_MAGIC, 0x01, struct colorful_driver_info)
#define COLORFUL_IOC_GET_INT      _IOWR(COLORFUL_CLEVO_MAGIC, 0x02, struct colorful_dchu_int_req)
#define COLORFUL_IOC_SET_INT      _IOWR(COLORFUL_CLEVO_MAGIC, 0x03, struct colorful_dchu_int_req)
#define COLORFUL_IOC_GET_BUF      _IOWR(COLORFUL_CLEVO_MAGIC, 0x04, struct colorful_dchu_buf_req)
#define COLORFUL_IOC_SET_BUF      _IOWR(COLORFUL_CLEVO_MAGIC, 0x05, struct colorful_dchu_buf_req)
#define COLORFUL_IOC_SET_BUF_EX   _IOWR(COLORFUL_CLEVO_MAGIC, 0x06, struct colorful_dchu_buf_req)

#endif /* _UAPI_COLORFUL_CLEVO_H */
