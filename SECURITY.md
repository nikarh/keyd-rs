# Security

keyd-rs runs as root and reads every key typed on the machine. A security issue is a way past what it is meant to
allow: memory unsafety in the daemon, a crash or hang that a client, a config or an input device can cause, keys read
or injected by someone who can't reach the socket, or the socket, its lock or the processes it starts given wider
access than documented.

By design, as in keyd, these are not: `command()` runs as root, and `keyd bind` over the socket accepts it, so whoever
can write `/etc/keyd` or reach the socket (root and the `keyd` group) can run commands as root.

Please report an issue privately, through
[GitHub's vulnerability reporting](https://github.com/nikarh/keyd-rs/security/advisories/new), not in a public
issue, with what it needs (a config, a device, group membership) and how to reproduce it.
