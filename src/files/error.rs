//! Errors of file work, in words that say what to try next.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The connection broke or could not be made. Worth trying again.
    Network,
    /// The server says "not now" (too many users, file busy). Worth trying again.
    Busy,
    /// Wrong user name or password, or sign-in refused.
    Auth,
    Denied,
    NotFound,
    Exists,
    NoSpace,
    Unsupported,
    /// The certificate is not trusted, or changed.
    Certificate,
    Cancelled,
    /// Something on this PC (disk, permissions).
    Local,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FsError {
    pub kind: Kind,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, FsError>;

impl FsError {
    pub fn new(kind: Kind, message: impl Into<String>) -> FsError {
        FsError { kind, message: message.into() }
    }
    pub fn cancelled() -> FsError {
        FsError::new(Kind::Cancelled, "Cancelled.")
    }
    pub fn lost() -> FsError {
        FsError::new(Kind::Network, "The connection to the server was lost.")
    }
    /// Trying again later can help.
    pub fn transient(&self) -> bool {
        matches!(self.kind, Kind::Network | Kind::Busy)
    }
    /// Adds what was being done: `Could not open /srv: …`.
    pub fn context(mut self, what: impl fmt::Display) -> FsError {
        if self.kind != Kind::Cancelled {
            self.message = format!("{what}: {}", self.message);
        }
        self
    }
    /// A problem on this PC.
    pub fn local(what: impl fmt::Display, e: &std::io::Error) -> FsError {
        use std::io::ErrorKind as K;
        let text = match (e.raw_os_error(), e.kind()) {
            // ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL
            (Some(112) | Some(39), _) => return FsError::new(Kind::NoSpace, format!("{what}: this drive is full. Free some space, then retry.")),
            // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
            (Some(32) | Some(33), _) => "the file is open in another program. Close it there, then retry.".to_string(),
            (Some(206), _) => "the path is too long for Windows.".to_string(),
            (_, K::PermissionDenied) => "Windows does not allow access to it. Choose another folder, or check its permissions.".to_string(),
            (_, K::NotFound) => "it is no longer there.".to_string(),
            _ => e.to_string(),
        };
        FsError::new(Kind::Local, format!("{what}: {text}"))
    }
    /// A broken or refused connection.
    pub fn net(e: &std::io::Error) -> FsError {
        use std::io::ErrorKind as K;
        let text = match e.kind() {
            K::ConnectionRefused => "the server refused the connection. Check the port, and that the server program is running.".to_string(),
            K::TimedOut => "the server did not answer in time.".to_string(),
            K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof | K::NotConnected => "the connection to the server was lost.".to_string(),
            _ if e.raw_os_error() == Some(11001) || e.raw_os_error() == Some(11004) => "that server name could not be found. Check the address for typing mistakes, and your internet connection.".to_string(),
            _ => e.to_string(),
        };
        FsError::new(Kind::Network, capital(&text))
    }
}

pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FsError {}
