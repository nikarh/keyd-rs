/* Prints the kernel constants keyd-rs hardcodes in src/input.rs, as `name value` lines, for tests/kernel.rs. */
#include <stdio.h>
#include <linux/input.h>
#include <linux/uinput.h>

#define P(x) printf("%s %ld\n", #x, (long)(x))

int main(void)
{
	P(EV_SYN); P(EV_KEY); P(EV_REL); P(EV_ABS); P(EV_MSC); P(EV_LED); P(EV_REP); P(EV_MAX);
	P(SYN_REPORT); P(SYN_DROPPED);
	P(REL_X); P(REL_Y); P(REL_Z); P(REL_HWHEEL); P(REL_WHEEL);
	P(ABS_X); P(ABS_Y);
	P(LED_NUML); P(LED_CAPSL); P(LED_MISC);
	P(KEY_MAX); P(KEY_1); P(KEY_0); P(KEY_Q); P(KEY_W); P(KEY_E); P(KEY_R); P(KEY_T); P(KEY_Y);
	P(KEY_BRIGHTNESSUP); P(KEY_VOLUMEUP); P(KEY_TOUCHPAD_TOGGLE); P(KEY_TOUCHPAD_OFF); P(KEY_MICMUTE);
	P(KEY_ZOOM); P(KEY_VOICECOMMAND);
	P(BTN_LEFT); P(BTN_RIGHT); P(BTN_MIDDLE); P(BTN_SIDE); P(BTN_EXTRA); P(BTN_FORWARD); P(BTN_BACK); P(BTN_TASK);
	P(BUS_USB); P(UINPUT_MAX_NAME_SIZE); P(ABS_CNT);
	P(sizeof(struct input_event)); P(sizeof(struct uinput_user_dev));
	return 0;
}
