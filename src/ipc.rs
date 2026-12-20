//! keyd's socket protocol (`ipc.c`): one fixed-size message each way, in the layout of keyd's
//! `struct ipc_message`, so that keyd's own clients and keyd-rs's are interchangeable.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use rustix::fs::{FlockOperation, Mode, OFlags};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

pub const SOCKET_PATH: &str = "/var/run/keyd.socket";
pub const MAX_MESSAGE_DATA: usize = 4096;

pub const SUCCESS: i32 = 0;
pub const FAIL: i32 = 1;
pub const BIND: i32 = 2;
pub const INPUT: i32 = 3;
pub const MACRO: i32 = 4;
pub const RELOAD: i32 = 5;
pub const LAYER_LISTEN: i32 = 6;

/// keyd's `struct ipc_message`: `int type; uint32_t timeout; char data[4096]; size_t sz;`.
#[repr(C)]
struct Layout {
    ty: i32,
    timeout: u32,
    data: [u8; MAX_MESSAGE_DATA],
    sz: usize,
}

pub const MESSAGE_SIZE: usize = size_of::<Layout>();
const SZ_OFFSET: usize = std::mem::offset_of!(Layout, sz);
const DATA_OFFSET: usize = std::mem::offset_of!(Layout, data);

/// A message as it goes over the socket.
#[derive(Clone)]
pub struct Message(pub [u8; MESSAGE_SIZE]);

impl Default for Message {
    fn default() -> Self {
        Self([0; MESSAGE_SIZE])
    }
}

impl Message {
    /// A message with `data`, cut to the maximum size.
    #[must_use]
    pub fn new(ty: i32, timeout: u32, data: &[u8]) -> Self {
        let mut m = Self::default();
        m.0[..4].copy_from_slice(&ty.to_ne_bytes());
        m.0[4..8].copy_from_slice(&timeout.to_ne_bytes());
        let n = data.len().min(MAX_MESSAGE_DATA);
        m.0[DATA_OFFSET..DATA_OFFSET + n].copy_from_slice(&data[..n]);
        m.0[SZ_OFFSET..SZ_OFFSET + size_of::<usize>()].copy_from_slice(&n.to_ne_bytes());
        m
    }

    #[must_use]
    pub fn ty(&self) -> i32 {
        i32::from_ne_bytes(self.0[..4].try_into().unwrap_or_default())
    }

    #[must_use]
    pub fn timeout(&self) -> u32 {
        u32::from_ne_bytes(self.0[4..8].try_into().unwrap_or_default())
    }

    /// The `sz` field, which a client may set to anything.
    #[must_use]
    pub fn sz(&self) -> usize {
        usize::from_ne_bytes(
            self.0[SZ_OFFSET..SZ_OFFSET + size_of::<usize>()]
                .try_into()
                .unwrap_or_default(),
        )
    }

    /// The whole data field.
    #[must_use]
    pub fn data_field(&self) -> &[u8] {
        &self.0[DATA_OFFSET..DATA_OFFSET + MAX_MESSAGE_DATA]
    }

    /// The data, `sz` bytes of it (all of the field if `sz` is larger).
    #[must_use]
    pub fn data(&self) -> &[u8] {
        let f = self.data_field();
        f.get(..self.sz()).unwrap_or(f)
    }

    /// A failure reply, with keyd's `vsnprintf` into the data field: the text is cut to 4095 bytes, but `sz` is
    /// the length of the whole text.
    #[must_use]
    pub fn fail(text: &str) -> Self {
        let mut m = Self::new(
            FAIL,
            0,
            text.as_bytes()
                .get(..MAX_MESSAGE_DATA - 1)
                .unwrap_or(text.as_bytes()),
        );
        m.0[SZ_OFFSET..SZ_OFFSET + size_of::<usize>()].copy_from_slice(&text.len().to_ne_bytes());
        m
    }
}

/// Sends a request to the daemon and waits for its reply (keyd's `ipc_exec`).
pub fn request(socket: &Path, msg: &Message) -> io::Result<Message> {
    let fd = connect(socket)?;
    write_all(&fd, &msg.0)?;
    let mut reply = Message::default();
    read_exact(&fd, &mut reply.0)?;
    Ok(reply)
}

/// Connects to the daemon's socket.
pub fn connect(socket: &Path) -> io::Result<OwnedFd> {
    let fd = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    rustix::net::connect(&fd, &SocketAddrUnix::new(socket)?)?;
    Ok(fd)
}

pub fn write_all(fd: impl AsFd, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        match rustix::io::write(&fd, buf) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => buf = buf.get(n..).unwrap_or_default(),
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub fn read_exact(fd: impl AsFd, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        match rustix::io::read(&fd, &mut *buf) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => buf = &mut buf[n..],
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// The daemon's listening socket and the lock that makes it the only one.
pub struct Server {
    pub socket: OwnedFd,
    _lock: OwnedFd,
}

#[derive(Debug)]
pub enum ServerError {
    /// Another daemon holds the lock.
    Locked,
    Io(&'static str, io::Error),
}

impl Server {
    /// Takes the lock `<path>.lock` and listens on `path`, mode 0660 and group `group` (keyd's
    /// `ipc_create_server`). The socket is made at a temporary path with the final owner and mode, then renamed:
    /// at no time can anyone outside the group connect, or is there no socket at `path` while an old one is
    /// replaced. keyd instead makes itself group `keyd` for good, which its commands then inherit.
    pub fn create(path: &Path, group: Option<u32>) -> Result<Self, ServerError> {
        let with_suffix = |s: &str| {
            let mut p = path.as_os_str().to_owned();
            p.push(s);
            std::path::PathBuf::from(p)
        };
        let lock_path = with_suffix(".lock");
        let tmp_path = with_suffix(".new");

        let lock = rustix::fs::open(
            &lock_path,
            OFlags::CREATE | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::from(0o600),
        )
        .map_err(|e| ServerError::Io("open the lock", e.into()))?;
        match rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Err(ServerError::Locked),
            Err(e) => return Err(ServerError::Io("lock", e.into())),
        }

        let socket = rustix::net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| ServerError::Io("socket", e.into()))?;

        let _ = rustix::fs::unlink(&tmp_path);
        let addr =
            SocketAddrUnix::new(&tmp_path).map_err(|e| ServerError::Io("socket path", e.into()))?;
        // Owner only until the group is set: bind creates the file with the umask's mode.
        let old = rustix::process::umask(Mode::from(0o177));
        let bound = rustix::net::bind(&socket, &addr);
        rustix::process::umask(old);
        bound.map_err(|e| ServerError::Io("bind", e.into()))?;

        let setup = (|| {
            if let Some(gid) = group {
                rustix::fs::chown(&tmp_path, None, Some(rustix::fs::Gid::from_raw(gid)))
                    .map_err(|e| ServerError::Io("chown", e.into()))?;
            }
            rustix::fs::chmod(&tmp_path, Mode::from(0o660))
                .map_err(|e| ServerError::Io("chmod", e.into()))?;
            rustix::net::listen(&socket, 20).map_err(|e| ServerError::Io("listen", e.into()))?;
            rustix::fs::rename(&tmp_path, path).map_err(|e| ServerError::Io("rename", e.into()))
        })();

        if let Err(e) = setup {
            let _ = rustix::fs::unlink(&tmp_path);
            return Err(e);
        }

        Ok(Self {
            socket,
            _lock: lock,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_keyds() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!((MESSAGE_SIZE, DATA_OFFSET, SZ_OFFSET), (4112, 8, 4104));

        let m = Message::new(MACRO, 7, b"abc");
        assert_eq!(
            (m.ty(), m.timeout(), m.sz(), m.data()),
            (MACRO, 7, 3, &b"abc"[..])
        );

        let long = "x".repeat(5000);
        let f = Message::fail(&long);
        assert_eq!(
            (f.ty(), f.sz(), f.data().len()),
            (FAIL, 5000, MAX_MESSAGE_DATA)
        );
        assert_eq!(f.data_field()[MAX_MESSAGE_DATA - 1], 0);
    }

    #[test]
    fn server_socket() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("keyd-rs-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keyd.socket");

        let server = Server::create(&path, None).unwrap();
        assert!(matches!(
            Server::create(&path, None),
            Err(ServerError::Locked)
        ));

        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o660
        );
        assert!(!dir.join("keyd.socket.new").exists());

        let client = std::thread::spawn({
            let path = path.clone();
            move || request(&path, &Message::new(RELOAD, 0, b""))
        });
        let con = loop {
            match rustix::net::accept(&server.socket) {
                Ok(c) => break c,
                Err(rustix::io::Errno::AGAIN) => std::thread::yield_now(),
                Err(e) => panic!("{e}"),
            }
        };
        let mut req = Message::default();
        read_exact(&con, &mut req.0).unwrap();
        assert_eq!(req.ty(), RELOAD);
        write_all(&con, &Message::fail("nope").0).unwrap();
        let reply = client.join().unwrap().unwrap();
        assert_eq!((reply.ty(), reply.data()), (FAIL, &b"nope"[..]));

        drop(server);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
