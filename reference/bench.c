/*
 * keyd's keyboard core, timed: the events of a file through kbd_process_events(), as keyd's daemon feeds them
 * (timeouts at their deadlines), for benches/core.rs, which times keyd-rs on the same events.
 *
 * Usage: bench <config> <events> <passes> <instructions config> <cycles config>
 * The configs of the counters: on a hybrid CPU, generic events with the PMU of the core type to count on.
 * The events file: "<code> <pressed> <time ms>" per line, every key released at the end, so that the passes
 * repeat the same work. Prints: "<events> <ns> <instructions> <cycles> <checksum of the output>"; the counters
 * are user-space only, -1 where the kernel does not allow them.
 *
 * Built by build-bench.sh with keyd's own flags (-O3) and fork() and usleep() stubbed out (commands and macro
 * pauses cost nothing here, nor in the Rust bench).
 */
#include <linux/perf_event.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#include "keyd.h"

pid_t bench_fork(void) { return 1; }
int bench_usleep(useconds_t us) { (void)us; return 0; }

static uint64_t checksum = 0xcbf29ce484222325ull;

static void send_key(uint8_t code, uint8_t state)
{
	checksum = (checksum ^ code) * 0x100000001b3ull;
	checksum = (checksum ^ state) * 0x100000001b3ull;
}

static void on_layer_change(const struct keyboard *kbd, const struct layer *layer, uint8_t active)
{
	(void)kbd; (void)layer; (void)active;
}

static int counter(uint64_t config)
{
	struct perf_event_attr attr;
	memset(&attr, 0, sizeof attr);
	attr.type = PERF_TYPE_HARDWARE;
	attr.size = sizeof attr;
	attr.config = config;
	attr.disabled = 1;
	attr.exclude_kernel = 1;
	attr.exclude_hv = 1;
	return syscall(SYS_perf_event_open, &attr, 0, -1, -1, 0);
}

static long long count(int fd)
{
	long long v;
	if (fd < 0 || read(fd, &v, sizeof v) != sizeof v)
		return -1;
	return v;
}

static struct key_event *events;
static size_t nevents;

static void pass(struct keyboard *kbd, long offset)
{
	static long deadline;

	for (size_t i = 0; i < nevents; i++) {
		struct key_event ev = events[i];
		ev.timestamp += offset;
		while (deadline && ev.timestamp >= deadline) {
			struct key_event t = { 0, 0, deadline };
			long timeout = kbd_process_events(kbd, &t, 1);
			deadline = timeout > 0 ? deadline + timeout : 0;
		}
		long timeout = kbd_process_events(kbd, &ev, 1);
		deadline = timeout > 0 ? ev.timestamp + timeout : 0;
	}
}

int main(int argc, char *argv[])
{
	if (argc != 6) {
		fprintf(stderr, "usage: bench <config> <events> <passes> <instructions config> <cycles config>\n");
		return 1;
	}

	static struct config config;
	if (config_parse(&config, argv[1]) < 0) {
		fprintf(stderr, "bench: config\n");
		return 1;
	}

	FILE *f = fopen(argv[2], "r");
	if (!f)
		return 1;
	size_t cap = 1024;
	events = malloc(cap * sizeof *events);
	unsigned code, pressed;
	long time;
	while (fscanf(f, "%u %u %ld", &code, &pressed, &time) == 3) {
		if (nevents == cap)
			events = realloc(events, (cap *= 2) * sizeof *events);
		events[nevents++] = (struct key_event) { code, pressed, time };
	}
	fclose(f);
	long span = events[nevents - 1].timestamp + 10000;
	int passes = atoi(argv[3]);

	struct output output = { send_key, on_layer_change };
	struct keyboard *kbd = new_keyboard(&config, &output);

	/* A warm-up pass, outside the counted ones. */
	pass(kbd, 0);
	checksum = 0xcbf29ce484222325ull;

	int instructions = counter(strtoull(argv[4], NULL, 10));
	int cycles = counter(strtoull(argv[5], NULL, 10));
	struct timespec t0, t1;
	ioctl(instructions, PERF_EVENT_IOC_ENABLE, 0);
	ioctl(cycles, PERF_EVENT_IOC_ENABLE, 0);
	clock_gettime(CLOCK_MONOTONIC, &t0);
	for (int p = 1; p <= passes; p++)
		pass(kbd, p * span);
	clock_gettime(CLOCK_MONOTONIC, &t1);
	ioctl(instructions, PERF_EVENT_IOC_DISABLE, 0);
	ioctl(cycles, PERF_EVENT_IOC_DISABLE, 0);

	long long ns = (t1.tv_sec - t0.tv_sec) * 1000000000ll + (t1.tv_nsec - t0.tv_nsec);
	printf("%zu %lld %lld %lld %016llx\n", nevents * passes, ns, count(instructions), count(cycles),
	       (unsigned long long)checksum);
	return 0;
}
