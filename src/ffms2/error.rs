use std::ffi::{CStr, c_int};
use std::fmt;

use super::ffi;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io {
        what: String,
        source: std::io::Error,
    },
    Ffmpeg {
        what: String,
        reason: String,
    },
    /// The index file is damaged, or comes from another version of FFMS2 or FFmpeg.
    Index(String),
    IndexMismatch,
    Cancelled,
    Unsupported(String),
    OutOfRange(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { what, .. } => f.write_str(what),
            Error::Ffmpeg { what, reason } => write!(f, "{what}: {reason}"),
            Error::IndexMismatch => write!(f, "the index does not match the source file"),
            Error::Cancelled => write!(f, "indexing was cancelled"),
            Error::Index(m) | Error::Unsupported(m) | Error::OutOfRange(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    let what = what.into();
    move |source| Error::Io { what, source }
}

pub fn check(code: c_int, what: impl Into<String>) -> Result<c_int> {
    if code >= 0 {
        return Ok(code);
    }
    // FFmpeg negates the system's error numbers. Its own codes are four characters, far below.
    if code > -4096 {
        return Err(io(what)(std::io::Error::from_raw_os_error(-code)));
    }
    let mut text = [0; 256];
    unsafe { ffi::av_strerror(code, text.as_mut_ptr(), text.len()) };
    Err(Error::Ffmpeg {
        what: what.into(),
        reason: unsafe { CStr::from_ptr(text.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    })
}

pub fn out_of_memory(what: &str) -> Error {
    Error::Ffmpeg {
        what: what.to_string(),
        reason: "out of memory".to_string(),
    }
}

/// A macro in FFmpeg, out of reach for bindgen: `FFERRTAG('E', 'O', 'F', ' ')`.
pub const END_OF_FILE: c_int = -i32::from_le_bytes(*b"EOF ");

/// FFmpeg reports the end of a damaged file as an error too, only these mean the read failed.
pub fn is_io_error(code: c_int) -> bool {
    [
        libc::EIO,
        libc::ETIMEDOUT,
        libc::EPROTO,
        libc::EADDRINUSE,
        libc::EADDRNOTAVAIL,
        libc::ENETDOWN,
        libc::ENETUNREACH,
        libc::ENETRESET,
        libc::ECONNABORTED,
        libc::ECONNRESET,
        libc::ECONNREFUSED,
        libc::EHOSTUNREACH,
        libc::ESTALE,
    ]
    .contains(&-code)
}
