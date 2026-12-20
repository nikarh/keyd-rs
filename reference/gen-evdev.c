/*
 * Prints the table of evdev key codes from 256 to KEY_MAX that keyd maps to its own codes, generated from the
 * cases of device_read_event() in keyd's device.c (gen-tables.sh extracts them into evdev-cases.inc).
 */
#include <stdio.h>
#include <linux/input.h>

#include "keys.h"

int main(void)
{
	int code;

	printf("/// keyd's code for each evdev key code from 256 to `KEY_MAX`, or 0 for one keyd ignores.\n");
	printf("pub static EVDEV_HIGH_CODES: [u8; %d] = [\n", KEY_MAX + 1 - 256);
	for (code = 256; code <= KEY_MAX; code++) {
		int out = 0;
		struct { int code; } ev = { code };

		switch (ev.code) {
#include "evdev-cases.inc"
		}

		printf("    %d,%s", out, (code - 255) % 16 ? "" : "\n");
	}
	printf("\n];\n");
	return 0;
}
