//! Unix domain sockets, used to exchange events with programs on the same computer. Also available
//! on Windows. See doc/EventProtocol.md.

use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use socket2::{Domain, SockAddr, Socket, Type};

use crate::event_io_processor::remote_events::MAX_MESSAGE_SIZE;

/// Accepts connections until it is closed.
pub(crate) struct DomainListener {
    socket: Socket,
    path: PathBuf,
    closed: AtomicBool,
}

impl DomainListener {
    /// Creates the file of the socket. Only the user of this program can connect.
    pub fn bind(path: &Path) -> io::Result<DomainListener> {
        let address = SockAddr::unix(path)?;
        let mut socket = new_socket()?;
        if let Err(err) = socket.bind(&address) {
            if !is_unused_socket(path) {
                return Err(err);
            }
            // The program that created the file was killed.
            std::fs::remove_file(path)?;
            socket = new_socket()?;
            socket.bind(&address)?;
        }
        let listener = DomainListener {
            socket,
            path: path.to_path_buf(),
            closed: AtomicBool::new(false),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        // On Windows, the permissions of the folder are used.
        listener.socket.listen(128)?;
        Ok(listener)
    }

    /// Returns None if the listener was closed.
    pub fn accept(&self) -> Option<io::Result<Socket>> {
        let result = self.socket.accept().map(|(socket, _)| socket);
        (!self.closed.load(Ordering::SeqCst)).then_some(result)
    }

    /// Ends a waiting [accept](Self::accept) and removes the file.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            // There is no other way to wake up the thread that works on all systems.
            let _ = connect(&self.path);
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for DomainListener {
    fn drop(&mut self) {
        self.close();
    }
}

fn new_socket() -> io::Result<Socket> {
    Socket::new(Domain::UNIX, Type::STREAM, None)
}

pub(crate) fn connect(path: &Path) -> io::Result<Socket> {
    let socket = new_socket()?;
    socket.connect(&SockAddr::unix(path)?)?;
    Ok(socket)
}

/// Checks if the file is a socket that nobody listens to. Other files must not be removed.
fn is_unused_socket(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    let is_socket = {
        use std::os::unix::fs::FileTypeExt;
        metadata.file_type().is_socket()
    };
    #[cfg(windows)]
    let is_socket = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && metadata.len() == 0
            && metadata.is_file()
    };
    #[cfg(not(any(unix, windows)))]
    let is_socket = {
        let _ = metadata;
        false
    };
    is_socket && connect(path).is_err_and(|err| err.kind() == ErrorKind::ConnectionRefused)
}

/// Appends a message: the size in bytes as 32 bit number with the highest byte first and the text.
pub(crate) fn add_message(buffer: &mut Vec<u8>, message: &str) {
    buffer.extend_from_slice(&(message.len() as u32).to_be_bytes());
    buffer.extend_from_slice(message.as_bytes());
}

/// Reads a message, waits if there is none. Returns None at the end of the connection.
pub(crate) fn read_message(reader: &mut impl Read) -> io::Result<Option<String>> {
    let mut size = [0; 4];
    match reader.read_exact(&mut size) {
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let size = u32::from_be_bytes(size) as usize;
    if size > MAX_MESSAGE_SIZE {
        let message = format!("The message is too large ({} bytes)", size);
        return Err(io::Error::new(ErrorKind::InvalidData, message));
    }
    let mut text = vec![0; size];
    reader.read_exact(&mut text)?;
    String::from_utf8(text)
        .map(Some)
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))
}

pub(crate) fn write_all(mut socket: &Socket, buffer: &[u8]) -> io::Result<()> {
    socket.write_all(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_as_written() {
        let mut buffer = Vec::new();
        for message in ["a", "", "äöü€"] {
            add_message(&mut buffer, message);
        }
        assert_eq!(buffer[..5], [0, 0, 0, 1, b'a']);
        let mut reader = buffer.as_slice();
        for message in ["a", "", "äöü€"] {
            assert_eq!(read_message(&mut reader).unwrap().unwrap(), message);
        }
        assert!(read_message(&mut reader).unwrap().is_none());

        for illegal in [
            &[0, 0, 0, 2, b'a'][..],
            &[0, 0, 0, 1, 0xff],
            &[0, 0x10, 0, 1, b'a'],
            &[0xff, 0xff, 0xff, 0xff],
        ] {
            assert!(read_message(&mut &illegal[..]).is_err(), "{:?}", illegal);
        }
    }

    #[test]
    fn only_unused_sockets_are_replaced() {
        let path = std::env::temp_dir().join(format!("rfsm_{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "").unwrap();
        assert!(DomainListener::bind(&path).is_err());
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();

        let first = DomainListener::bind(&path).unwrap();
        assert!(DomainListener::bind(&path).is_err());
        assert!(connect(&path).is_ok());
        first.close();
        assert!(!path.exists());
        assert!(matches!(first.accept(), None | Some(Ok(_))));

        // Like a program that was killed.
        let socket = new_socket().unwrap();
        socket.bind(&SockAddr::unix(&path).unwrap()).unwrap();
        drop(socket);
        assert!(path.exists() || cfg!(not(windows)));
        drop(DomainListener::bind(&path).unwrap());
        assert!(!path.exists());
    }
}
