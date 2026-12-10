use std::fmt;

/// Failure to acquire the quill framebuffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Another [`crate::Quill`] handle is already live in this process.
    AlreadyTaken,
    /// `quill_init` returned a non-zero code. Sticky for the process lifetime.
    Init(i32),
    /// The framebuffer is not `QImage::Format_RGB32`.
    UnsupportedFormat(i32),
    /// quill reported a nonsensical width/height/stride.
    InvalidGeometry { width: i32, height: i32, stride: i32 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyTaken => write!(f, "quill framebuffer is already in use"),
            Self::Init(code) => write!(f, "quill_init failed with code {code}"),
            Self::UnsupportedFormat(fmt) => {
                write!(f, "unsupported framebuffer format {fmt} (expected RGB32 = 4)")
            }
            Self::InvalidGeometry { width, height, stride } => {
                write!(f, "invalid framebuffer geometry {width}x{height} stride {stride}")
            }
        }
    }
}

impl std::error::Error for Error {}
