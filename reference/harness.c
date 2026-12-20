/*
 * Drives keyd's own config parser and keyboard logic from commands on stdin, printing what they do, for the
 * differential tests (tests/differential.rs), which run the same commands through keyd-rs and compare the output.
 *
 * Commands, one per line:
 *   config <path>            parse a config file: keyd's warnings, "parse <ret>", then a dump of the config
 *   kbd                      a keyboard for the last config
 *   ev <code> <0|1> <time>   a key event (code 0: a timeout): its output, then "t <timeout>"
 *   eval <expression>        keyd bind: "eval <ret> <error>"
 *   dev <minx> <maxx> <miny> <maxy>   a device for devev, with these axis ranges
 *   devev <type> <code> <value>       an input event of that device: what device_read_event() makes of it
 *   uid <num_keys> <absmask> <relmask> <name in hex>   generate_uid()
 * Each command's output ends with a line ".".
 *
 * Built by build-harness.sh with fork() and usleep() replaced by functions that print what keyd would do.
 */
#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <unistd.h>

#include "keyd.h"

uint32_t generate_uid(uint32_t num_keys, uint8_t absmask, uint8_t relmask, const char *name);

static struct config config;
static struct keyboard *kbd;
static struct device dev;
static int devpipe[2] = { -1, -1 };

static void put_bytes(const char *s)
{
	for (; *s; s++) {
		unsigned char c = *s;
		if (c > 0x20 && c < 0x7f && c != '\\')
			putchar(c);
		else
			printf("\\x%02x", c);
	}
}

pid_t harness_fork(void)
{
	printf("command\n");
	/* The parent's side: keyd then waits for a child that doesn't exist, and returns. */
	return 1;
}

int harness_usleep(useconds_t us)
{
	printf("sleep %u\n", us);
	return 0;
}

static void dump_descriptor(const struct descriptor *d)
{
	const union descriptor_arg *a = d->args;

	switch (d->op) {
	case 0: printf("-"); break;
	case OP_KEYSEQUENCE: printf("ks %d %d", a[0].code, a[1].mods); break;
	case OP_ONESHOT: printf("oneshot %d", a[0].idx); break;
	case OP_ONESHOTM: printf("oneshotm %d %d", a[0].idx, a[1].idx); break;
	case OP_ONESHOTK: printf("oneshotk %d %d", a[0].idx, a[1].idx); break;
	case OP_LAYERM: printf("layerm %d %d", a[0].idx, a[1].idx); break;
	case OP_SWAP: printf("swap %d", a[0].idx); break;
	case OP_SWAPM: printf("swapm %d %d", a[0].idx, a[1].idx); break;
	case OP_LAYER: printf("layer %d", a[0].idx); break;
	case OP_LAYOUT: printf("layout %d", a[0].idx); break;
	case OP_CLEAR: printf("clear"); break;
	case OP_CLEARM: printf("clearm %d", a[0].idx); break;
	case OP_OVERLOAD: printf("overload %d %d", a[0].idx, a[1].idx); break;
	case OP_OVERLOAD_TIMEOUT: printf("overloadt %d %d %u", a[0].idx, a[1].idx, a[2].timeout); break;
	case OP_OVERLOAD_TIMEOUT_TAP: printf("overloadt2 %d %d %u", a[0].idx, a[1].idx, a[2].timeout); break;
	case OP_OVERLOAD_IDLE_TIMEOUT: printf("overloadi %d %d %u", a[0].idx, a[1].idx, a[2].timeout); break;
	case OP_TOGGLE: printf("toggle %d", a[0].idx); break;
	case OP_TOGGLEM: printf("togglem %d %d", a[0].idx, a[1].idx); break;
	case OP_REPEAT: printf("repeat"); break;
	case OP_MACRO: printf("macro %d", a[0].idx); break;
	case OP_MACRO2: printf("macro2 %u %u %d", a[0].timeout, a[1].timeout, a[2].idx); break;
	case OP_COMMAND: printf("command %d", a[0].idx); break;
	case OP_TIMEOUT: printf("timeout %d %u %d", a[0].idx, a[1].timeout, a[2].idx); break;
	case OP_SCROLL_TOGGLE_ON: printf("scrollon %d", a[0].sensitivity); break;
	case OP_SCROLL_TOGGLE_OFF: printf("scrolloff"); break;
	case OP_SCROLL_TOGGLE: printf("scrollt %d", a[0].sensitivity); break;
	case OP_SCROLL: printf("scroll %d", a[0].sensitivity); break;
	default: printf("op%d", d->op); break;
	}
}

static void dump_macro(const struct macro *m)
{
	size_t i;

	for (i = 0; i < m->sz; i++)
		printf(" %d:%u", m->entries[i].type, m->entries[i].data);
}

static void dump_config(const struct config *c)
{
	size_t i, j;
	static const char *types[] = { "normal", "layout", "composite" };

	printf("layers %zu\n", c->nr_layers);
	for (i = 0; i < c->nr_layers; i++) {
		const struct layer *l = &c->layers[i];

		printf("layer %zu ", i);
		put_bytes(l->name);
		printf(" %s %d\n", types[l->type], l->mods);

		for (j = 0; j < 256; j++)
			if (l->keymap[j].op) {
				printf("  key %zu ", j);
				dump_descriptor(&l->keymap[j]);
				printf("\n");
			}

		for (j = 0; j < l->nr_chords; j++) {
			size_t k;
			printf("  chord");
			for (k = 0; k < l->chords[j].sz; k++)
				printf(" %d", l->chords[j].keys[k]);
			printf(" = ");
			dump_descriptor(&l->chords[j].d);
			printf("\n");
		}

		if (l->type == LT_COMPOSITE) {
			printf("  constituents");
			for (j = 0; j < l->nr_constituents; j++)
				printf(" %d", l->constituents[j]);
			printf("\n");
		}
	}

	printf("descriptors %zu\n", c->nr_descriptors);
	for (i = 0; i < c->nr_descriptors; i++) {
		printf("  %zu ", i);
		dump_descriptor(&c->descriptors[i]);
		printf("\n");
	}

	printf("macros %zu\n", c->nr_macros);
	for (i = 0; i < c->nr_macros; i++) {
		printf("  %zu", i);
		dump_macro(&c->macros[i]);
		printf("\n");
	}

	printf("commands %zu\n", c->nr_commands);
	for (i = 0; i < c->nr_commands; i++) {
		printf("  %zu ", i);
		put_bytes(c->commands[i].cmd);
		printf("\n");
	}

	printf("ids %zu wildcard %d\n", c->nr_ids, c->wildcard);
	for (i = 0; i < c->nr_ids; i++) {
		printf("  %d ", c->ids[i].flags);
		put_bytes(c->ids[i].id);
		printf("\n");
	}

	for (i = 0; i < 256; i++)
		if (c->aliases[i][0]) {
			printf("alias %zu ", i);
			put_bytes(c->aliases[i]);
			printf("\n");
		}

	printf("globals %ld %ld %ld %ld %ld %ld %ld %d %d ", c->macro_timeout, c->macro_sequence_timeout,
	       c->macro_repeat_timeout, c->oneshot_timeout, c->overload_tap_timeout, c->chord_interkey_timeout,
	       c->chord_hold_timeout, c->layer_indicator, c->disable_modifier_guard);
	put_bytes(c->default_layout);
	printf("\n");
}

static void send_key(uint8_t code, uint8_t state)
{
	printf("k %d %d\n", code, state);
}

static void on_layer_change(const struct keyboard *k, const struct layer *layer, uint8_t state)
{
	printf("l ");
	put_bytes(layer->name);
	printf(" %d\n", state);
}

int main(void)
{
	static char line[8192];
	const struct output output = { .send_key = send_key, .on_layer_change = on_layer_change };

	suppress_colours = 1;
	setvbuf(stdout, NULL, _IOFBF, 1 << 16);

	while (fgets(line, sizeof line, stdin)) {
		size_t len = strlen(line);

		if (len && line[len - 1] == '\n')
			line[--len] = 0;

		if (!strncmp(line, "config ", 7)) {
			int ret = config_parse(&config, line + 7);
			printf("parse %d\n", ret < 0 ? -1 : ret);
			if (ret >= 0)
				dump_config(&config);
		} else if (!strcmp(line, "kbd")) {
			kbd = new_keyboard(&config, &output);
		} else if (!strncmp(line, "ev ", 3)) {
			int code, pressed;
			long time;
			struct key_event ev;

			if (sscanf(line + 3, "%d %d %ld", &code, &pressed, &time) != 3)
				return 2;

			ev.code = code;
			ev.pressed = pressed;
			ev.timestamp = time;
			printf("t %ld\n", kbd_process_events(kbd, &ev, 1));
		} else if (!strncmp(line, "eval ", 5)) {
			static struct config scratch;
			int ret;

			/* After a parse, keyd's current file points into a stack frame that is gone: parse a file
			   without bindings, which leaves it NULL, so that warnings print without a location. */
			config_parse(&scratch, getenv("HARNESS_EMPTY_CONF"));
			ret = kbd_eval(kbd, line + 5);
			printf("eval %d %s\n", ret < 0 ? -1 : ret, ret < 0 ? errstr : "");
		} else if (!strncmp(line, "dev ", 4)) {
			if (devpipe[0] < 0 && pipe(devpipe))
				return 3;
			memset(&dev, 0, sizeof dev);
			dev.fd = devpipe[0];
			if (sscanf(line + 4, "%u %u %u %u", &dev._minx, &dev._maxx, &dev._miny, &dev._maxy) != 4)
				return 2;
		} else if (!strncmp(line, "devev ", 6)) {
			struct input_event ev = {0};
			struct device_event *de;
			int type, code, value;

			if (sscanf(line + 6, "%d %d %d", &type, &code, &value) != 3)
				return 2;
			ev.type = type;
			ev.code = code;
			ev.value = value;
			if (write(devpipe[1], &ev, sizeof ev) != sizeof ev)
				return 3;

			de = device_read_event(&dev);
			if (!de)
				printf("none\n");
			else switch (de->type) {
			case DEV_KEY: printf("key %d %d\n", de->code, de->pressed); break;
			case DEV_LED: printf("led %d %d\n", de->code, de->pressed); break;
			case DEV_MOUSE_MOVE: printf("move %d %d\n", de->x, de->y); break;
			case DEV_MOUSE_MOVE_ABS: printf("abs %d %d\n", de->x, de->y); break;
			case DEV_MOUSE_SCROLL: printf("scroll %d %d\n", de->x, de->y); break;
			default: printf("other %d\n", de->type); break;
			}
		} else if (!strncmp(line, "uid ", 4)) {
			unsigned num_keys, absmask, relmask;
			char hex[1024], name[512] = {0};
			size_t i;

			if (sscanf(line + 4, "%u %u %u %1023s", &num_keys, &absmask, &relmask, hex) != 4)
				return 2;
			for (i = 0; hex[2 * i] && hex[2 * i + 1] && i < sizeof name - 1; i++)
				sscanf(hex + 2 * i, "%2hhx", (unsigned char *)&name[i]);
			printf("uid %u\n", generate_uid(num_keys, absmask, relmask, name));
		} else {
			return 2;
		}

		printf(".\n");
	}

	fflush(stdout);
	return 0;
}
