//! The panel's pixel format: quill's `QImage::Format_RGB32`, bytes `B,G,R,X`.

use bytemuck::{Pod, Zeroable};

/// Max-minus-min channel spread above which a pixel counts as colour.
/// Keeps antialiased gray text from triggering slow colour waveforms.
pub const CHROMA_THRESHOLD: u8 = 24;

/// One BGRX32 pixel, byte-compatible with quill's framebuffer.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Pod, Zeroable)]
pub struct Bgrx {
    pub b: u8,
    pub g: u8,
    pub r: u8,
    pub x: u8,
}

impl Bgrx {
    pub const WHITE: Self = Self::new(255, 255, 255);

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { b, g, r, x: 0xFF }
    }

    /// Whether this pixel needs a colour waveform to look right.
    pub fn is_chromatic(self) -> bool {
        let max = self.r.max(self.g).max(self.b);
        let min = self.r.min(self.g).min(self.b);
        max - min > CHROMA_THRESHOLD
    }
}

#[cfg(feature = "slint")]
mod slint_pixel {
    use super::Bgrx;
    use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};

    impl TargetPixel for Bgrx {
        fn blend(&mut self, c: PremultipliedRgbaColor) {
            let inv = (u8::MAX - c.alpha) as u16;
            let mix = |dst: u8, src: u8| (dst as u16 * inv / 255) as u8 + src;
            self.r = mix(self.r, c.red);
            self.g = mix(self.g, c.green);
            self.b = mix(self.b, c.blue);
            self.x = 0xFF;
        }

        fn from_rgb(r: u8, g: u8, b: u8) -> Self {
            Self::new(r, g, b)
        }

        /// Paper is white: transparent UI regions should not come out black.
        fn background() -> Self {
            Self::WHITE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "slint")]
    use slint::platform::software_renderer::{PremultipliedRgbaColor, TargetPixel};

    #[test]
    fn byte_layout_matches_quill() {
        let px = Bgrx::new(0x11, 0x22, 0x33);
        assert_eq!(bytemuck::bytes_of(&px), &[0x33, 0x22, 0x11, 0xFF]);
    }

    #[test]
    fn grays_are_not_chromatic() {
        assert!(!Bgrx::new(0, 0, 0).is_chromatic());
        assert!(!Bgrx::new(128, 130, 120).is_chromatic());
        assert!(Bgrx::new(229, 57, 53).is_chromatic());
    }

    #[cfg(feature = "slint")]
    #[test]
    fn opaque_blend_replaces() {
        let mut px = Bgrx::WHITE;
        px.blend(PremultipliedRgbaColor { red: 10, green: 20, blue: 30, alpha: 255 });
        assert_eq!(px, Bgrx::new(10, 20, 30));
    }

    #[cfg(feature = "slint")]
    #[test]
    fn half_blend_over_white() {
        let mut px = Bgrx::WHITE;
        // 50% black, premultiplied.
        px.blend(PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 128 });
        assert_eq!(px, Bgrx::new(127, 127, 127));
    }
}
