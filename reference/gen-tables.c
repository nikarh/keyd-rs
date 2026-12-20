/*
 * Prints keyd's key name table or its unicode table as Rust source. Built and run by gen-tables.sh against
 * upstream's keys.c and unicode.c, so keyd-rs uses exactly the names and codepoint indices keyd does.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "keys.h"
/* Included rather than linked, for the size of its table. */
#include "unicode.c"

static void print_str(const char *s)
{
	if (!s) {
		printf("None");
		return;
	}

	printf("Some(b\"");
	for (; *s; s++) {
		unsigned char c = *s;
		if (c == '"' || c == '\\')
			printf("\\%c", c);
		else if (c >= 0x20 && c < 0x7f)
			putchar(c);
		else
			printf("\\x%02x", c);
	}
	printf("\")");
}

static int cmp(const void *a, const void *b)
{
	uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;
	return x < y ? -1 : x > y;
}

int main(int argc, char *argv[])
{
	size_t i;

	if (argc == 2 && !strcmp(argv[1], "keys")) {
		printf("pub static KEYCODE_TABLE: [KeyName; 256] = [\n");
		for (i = 0; i < 256; i++) {
			printf("    KeyName { name: ");
			print_str(keycode_table[i].name);
			printf(", alt_name: ");
			print_str(keycode_table[i].alt_name);
			printf(", shifted_name: ");
			print_str(keycode_table[i].shifted_name);
			printf(" },\n");
		}
		printf("];\n");
		return 0;
	}

	if (argc == 2 && !strcmp(argv[1], "unicode")) {
		size_t n = sizeof(unicode_table) / sizeof(unicode_table[0]);
		uint32_t *sorted;

		printf("/// keyd's table of codepoints: a codepoint is typed as the base-36 digits of its index here.\n");
		printf("pub static UNICODE_TABLE: [u32; %zu] = [\n", n);
		for (i = 0; i < n; i++)
			printf("%s%u,%s", i % 12 ? " " : "    ", unicode_table[i], i % 12 == 11 || i == n - 1 ? "\n" : "");
		printf("];\n\n");

		/* (codepoint, index of its first occurrence), sorted by codepoint, for a binary search. */
		sorted = malloc(n * sizeof *sorted);
		memcpy(sorted, unicode_table, n * sizeof *sorted);
		qsort(sorted, n, sizeof *sorted, cmp);

		size_t m = 0;
		for (i = 0; i < n; i++)
			if (i == 0 || sorted[i] != sorted[i - 1])
				sorted[m++] = sorted[i];

		printf("/// Each codepoint of [`UNICODE_TABLE`] once, sorted, with the index of its first occurrence.\n");
		printf("pub static UNICODE_INDEX: [(u32, u16); %zu] = [\n", m);
		for (i = 0; i < m; i++) {
			int idx = unicode_lookup_index(sorted[i]);
			printf("%s(%u, %d),%s", i % 6 ? " " : "    ", sorted[i], idx, i % 6 == 5 || i == m - 1 ? "\n" : "");
		}
		printf("];\n");
		return 0;
	}

	fprintf(stderr, "usage: %s keys|unicode\n", argv[0]);
	return 1;
}
