use quill_sys as sys;

/// How the panel should interpret the pixels being swapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Mono,
    Color,
}

/// An update class for [`crate::Quill::swap`], named after quill's semantic
/// wrappers. Behaviour notes come from quill's on-device probes; anything not
/// listed there is unverified on hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waveform {
    /// Mono, mode 0, partial: lowest latency. Use for live ink.
    MonoFast,
    /// Mono, mode 3, partial: cleaner grayscale for UI.
    MonoQuality,
    /// Colour, mode 4, partial: normal colour UI.
    Color,
    /// Colour, mode 4, full refresh. May be promoted to the whole panel.
    ColorFull,
    /// Escape hatch matching `quill_swap_ex`.
    Raw { mode: i32, full_refresh: bool, content: ContentType },
}

impl Waveform {
    /// `(mode, full_refresh, content_type)` as passed to `quill_swap_ex`.
    pub fn raw(self) -> (i32, i32, i32) {
        const MONO: i32 = sys::QUILL_CONTENT_MONO;
        const COLOR: i32 = sys::QUILL_CONTENT_COLOR;
        match self {
            Self::MonoFast => (sys::QUILL_MODE_FASTEST, 0, MONO),
            Self::MonoQuality => (sys::QUILL_MODE_COLOR3, 0, MONO),
            Self::Color => (sys::QUILL_MODE_COLOR4, 0, COLOR),
            Self::ColorFull => (sys::QUILL_MODE_COLOR4, 1, COLOR),
            Self::Raw { mode, full_refresh, content } => {
                let content = match content {
                    ContentType::Mono => MONO,
                    ContentType::Color => COLOR,
                };
                (mode, full_refresh as i32, content)
            }
        }
    }

    /// Whether this update can show colour on the panel.
    pub fn renders_color(self) -> bool {
        let (mode, _, content) = self.raw();
        content == sys::QUILL_CONTENT_COLOR && matches!(mode, 3..=5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_wrappers_match_quill_c() {
        assert_eq!(Waveform::MonoFast.raw(), (0, 0, 0));
        assert_eq!(Waveform::MonoQuality.raw(), (3, 0, 0));
        assert_eq!(Waveform::Color.raw(), (4, 0, 1));
        assert_eq!(Waveform::ColorFull.raw(), (4, 1, 1));
    }

    #[test]
    fn mode_one_is_not_color() {
        let w = Waveform::Raw { mode: 1, full_refresh: false, content: ContentType::Color };
        assert!(!w.renders_color());
        assert!(Waveform::Color.renders_color());
    }
}
