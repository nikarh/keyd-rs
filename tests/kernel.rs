//! Checks the kernel constants of `src/input.rs` against the C headers, through `reference/constants.c`.

use std::path::Path;
use std::process::Command;

use keyd::input::*;

#[test]
fn constants_match_the_kernel_headers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("constants");
    let status = Command::new("cc")
        .arg("-o")
        .arg(&bin)
        .arg(root.join("reference/constants.c"))
        .status()
        .expect("run cc");
    assert!(status.success());
    let out = String::from_utf8(Command::new(&bin).output().unwrap().stdout).unwrap();

    let ours: &[(&str, i64)] = &[
        ("EV_SYN", EV_SYN.into()),
        ("EV_KEY", EV_KEY.into()),
        ("EV_REL", EV_REL.into()),
        ("EV_ABS", EV_ABS.into()),
        ("EV_MSC", EV_MSC.into()),
        ("EV_LED", EV_LED.into()),
        ("EV_REP", EV_REP.into()),
        ("EV_MAX", EV_MAX.into()),
        ("SYN_REPORT", SYN_REPORT.into()),
        ("SYN_DROPPED", SYN_DROPPED.into()),
        ("REL_X", REL_X.into()),
        ("REL_Y", REL_Y.into()),
        ("REL_Z", REL_Z.into()),
        ("REL_HWHEEL", REL_HWHEEL.into()),
        ("REL_WHEEL", REL_WHEEL.into()),
        ("ABS_X", ABS_X.into()),
        ("ABS_Y", ABS_Y.into()),
        ("LED_NUML", LED_NUML.into()),
        ("LED_CAPSL", LED_CAPSL.into()),
        ("LED_MISC", LED_MISC.into()),
        ("KEY_MAX", KEY_MAX.into()),
        ("KEY_1", KEY_1.into()),
        ("KEY_0", KEY_0.into()),
        ("KEY_Q", KEY_Q.into()),
        ("KEY_W", KEY_W.into()),
        ("KEY_E", KEY_E.into()),
        ("KEY_R", KEY_R.into()),
        ("KEY_T", KEY_T.into()),
        ("KEY_Y", KEY_Y.into()),
        ("KEY_BRIGHTNESSUP", KEY_BRIGHTNESSUP.into()),
        ("KEY_VOLUMEUP", KEY_VOLUMEUP.into()),
        ("KEY_TOUCHPAD_TOGGLE", KEY_TOUCHPAD_TOGGLE.into()),
        ("KEY_TOUCHPAD_OFF", KEY_TOUCHPAD_OFF.into()),
        ("KEY_MICMUTE", KEY_MICMUTE.into()),
        ("KEY_ZOOM", KEY_ZOOM.into()),
        ("KEY_VOICECOMMAND", KEY_VOICECOMMAND.into()),
        ("BTN_LEFT", BTN_LEFT.into()),
        ("BTN_RIGHT", BTN_RIGHT.into()),
        ("BTN_MIDDLE", BTN_MIDDLE.into()),
        ("BTN_SIDE", BTN_SIDE.into()),
        ("BTN_EXTRA", BTN_EXTRA.into()),
        ("BTN_FORWARD", BTN_FORWARD.into()),
        ("BTN_BACK", BTN_BACK.into()),
        ("BTN_TASK", BTN_TASK.into()),
        ("BUS_USB", BUS_USB.into()),
        (
            "UINPUT_MAX_NAME_SIZE",
            UINPUT_MAX_NAME_SIZE.try_into().unwrap(),
        ),
        ("ABS_CNT", ABS_CNT.try_into().unwrap()),
        ("sizeof(struct input_event)", EVENT_SIZE.try_into().unwrap()),
        (
            "sizeof(struct uinput_user_dev)",
            UINPUT_USER_DEV_SIZE.try_into().unwrap(),
        ),
    ];

    let theirs: Vec<(&str, i64)> = out
        .lines()
        .map(|l| {
            let (k, v) = l.rsplit_once(' ').unwrap();
            (k, v.parse().unwrap())
        })
        .collect();
    assert_eq!(theirs, ours);
}
