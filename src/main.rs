//! `keyd`: the daemon when run without arguments, and the commands that talk to it.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use keyd::daemon::{self, Paths};
use keyd::ipc::{self, Message};
use keyd::log;
use keyd::tables::keys::KEYCODE_TABLE;

const USAGE: &str = "usage: keyd [-v] [-h] [command] [<args>]

Without a command, runs the daemon.

Commands:
    monitor [-t]                   Print key events in real time (-t: with the time since the last one).
    check [<config file>...]       Check config files for errors (by default every .conf file of /etc/keyd).
    list-keys                      Print the valid key names.
    reload                         Make the daemon load its configs again.
    listen                         Print the layer changes of the daemon.
    bind <binding> [<binding>...]  Add bindings to every loaded config (\"reset\" removes them).
    input [-t <µs>] [<text>...]    Type text (or standard input), waiting <µs> between characters.
    do [-t <µs>] [<macro>...]      Run a macro (or standard input), waiting <µs> between its keys.

Options:
    -v, --version                  Print the version.
    -h, --help                     Print this help.
";

fn out(s: &str) {
    log::write_raw(s.as_bytes());
}

/// Sends a request and prints the daemon's text (keyd's `ipc_exec`). True on success.
fn request(socket: &Path, ty: i32, data: &[u8], timeout: u32) -> bool {
    if data.len() > ipc::MAX_MESSAGE_DATA {
        log::die("maximum input length exceeded");
    }

    let reply = match ipc::request(socket, &Message::new(ty, timeout, data)) {
        Ok(r) => r,
        Err(e) => {
            let _ = e;
            log::die(&format!(
                "failed to connect to \"{}\", make sure the daemon is running and you have permission to access the socket",
                socket.display()
            ));
        }
    };

    if reply.sz() > 0 {
        let mut text = reply.data().to_vec();
        text.push(b'\n');
        log::write_raw(&text);
    }
    reply.ty() != ipc::FAIL
}

/// The text of `input` and `do`: the arguments joined by spaces, or standard input.
fn read_input(args: &[String]) -> Vec<u8> {
    let buf = if args.is_empty() {
        let mut b = Vec::new();
        if let Err(e) = std::io::stdin().read_to_end(&mut b) {
            log::die(&format!("read: {e}"));
        }
        b
    } else {
        args.join(" ").into_bytes()
    };

    if buf.len() >= ipc::MAX_MESSAGE_DATA {
        log::die("maximum input length exceeded");
    }
    buf
}

/// `-t <n>` before the text: keyd's `atoi`, as an unsigned 32-bit value.
fn timeout_flag(args: &[String]) -> (u32, &[String]) {
    match args {
        [flag, n, rest @ ..] if flag == "-t" => {
            (keyd::strutil::atoi(n.as_bytes()).cast_unsigned(), rest)
        }
        _ => (0, args),
    }
}

fn check(paths: &Paths, files: &[String]) -> ExitCode {
    let mut ok = true;
    let mut validate = |path: &Path| {
        log::log(&format!("Parsing b{{{}}}\n", path.display()));
        let parsed = keyd::config::Config::parse_file(path, &paths.data_dir);
        log::warnings(&parsed.warnings);
        if parsed.config.is_none() {
            log::log("\tr{FAILED} (file does not exist?)\n");
            ok = false;
        } else if parsed.parse_warnings > 0 {
            ok = false;
        }
    };

    if files.is_empty() {
        let dir = match std::fs::read_dir(&paths.config_dir) {
            Ok(d) => d,
            Err(e) => {
                log::log(&format!("chdir: {e}\n"));
                return ExitCode::from(255);
            }
        };
        for ent in dir.flatten() {
            let path = paths.config_dir.join(ent.file_name());
            if path.as_os_str().len() > 5 && path.as_os_str().as_encoded_bytes().ends_with(b".conf")
            {
                validate(&path);
            }
        }
    } else {
        for f in files {
            validate(Path::new(f));
        }
    }

    if ok {
        log::log("\nNo errors found.\n");
        ExitCode::SUCCESS
    } else {
        ExitCode::from(255)
    }
}

fn list_keys() -> ExitCode {
    let mut s = String::new();
    for k in &KEYCODE_TABLE {
        for name in [k.name, k.alt_name, k.shifted_name].into_iter().flatten() {
            s.push_str(&String::from_utf8_lossy(name));
            s.push('\n');
        }
    }
    out(&s);
    ExitCode::SUCCESS
}

/// `keyd listen`: prints what the daemon says until it goes away or stdout does.
fn listen(socket: &Path) -> ExitCode {
    use rustix::event::{PollFd, PollFlags, poll};

    let Ok(con) = ipc::connect(socket) else {
        log::die(&format!(
            "failed to connect to \"{}\", make sure the daemon is running and you have permission to access the socket",
            socket.display()
        ));
    };
    if ipc::write_all(&con, &Message::new(ipc::LAYER_LISTEN, 0, b"").0).is_err() {
        return ExitCode::from(255);
    }

    let stdout = rustix::stdio::stdout();
    let mut buf = [0u8; 512];
    loop {
        let mut fds = [
            PollFd::new(&stdout, PollFlags::ERR),
            PollFd::new(&con, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => log::die(&format!("poll: {e}")),
        }
        if !fds[0].revents().is_empty() {
            return ExitCode::from(255);
        }
        if !fds[1].revents().is_empty() {
            match rustix::io::read(&con, &mut buf) {
                Ok(n) if n > 0 => {
                    if ipc::write_all(stdout, &buf[..n]).is_err() {
                        return ExitCode::from(255);
                    }
                }
                Err(rustix::io::Errno::INTR) => {}
                _ => return ExitCode::from(255),
            }
        }
    }
}

fn main() -> ExitCode {
    let level = std::env::var("KEYD_DEBUG").map_or(0, |v| keyd::strutil::atoi(v.as_bytes()));
    let colors =
        rustix::termios::isatty(rustix::stdio::stdout()) && std::env::var_os("NO_COLOR").is_none();
    log::init(level, colors);
    keyd::debug!(1, "Debug mode activated");

    let args: Vec<String> = std::env::args().skip(1).collect();
    let paths = Paths::default();
    let socket = PathBuf::from(&paths.socket);

    let Some((cmd, rest)) = args.split_first() else {
        daemon::run(paths);
    };

    match cmd.as_str() {
        "version" | "-v" | "--version" => {
            out(&format!(
                "keyd-rs {} (keyd 2.6.0)\n",
                env!("CARGO_PKG_VERSION")
            ));
            ExitCode::SUCCESS
        }
        "check" | "-c" | "--check" => check(&paths, rest),
        "monitor" | "-m" | "--monitor" => match rest {
            [h] if h == "-h" => {
                out(
                    "Usage: keyd monitor [-t]\n\n\t-t: Print the time in milliseconds between events.\n",
                );
                ExitCode::SUCCESS
            }
            [t] if t == "-t" => keyd::monitor::run(&paths.input_dir, true),
            _ => keyd::monitor::run(&paths.input_dir, false),
        },
        "bind" | "-e" | "--expression" => {
            let mut ok = true;
            for b in rest {
                ok &= request(&socket, ipc::BIND, b.as_bytes(), 0);
            }
            if ok {
                out("Success\n");
                ExitCode::SUCCESS
            } else {
                ExitCode::from(255)
            }
        }
        "input" | "do" => {
            let (timeout, text) = timeout_flag(rest);
            let ty = if cmd == "input" {
                ipc::INPUT
            } else {
                ipc::MACRO
            };
            if request(&socket, ty, &read_input(text), timeout) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        "listen" => listen(&socket),
        "reload" => {
            request(&socket, ipc::RELOAD, b"", 0);
            ExitCode::SUCCESS
        }
        "list-keys" => list_keys(),
        // help, -h, --help, and anything unknown, as in keyd.
        _ => {
            out(USAGE);
            ExitCode::SUCCESS
        }
    }
}
