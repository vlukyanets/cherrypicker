//! How the window's buffer relates to its logical size on outputs with a scale.
//!
//! With `wp_fractional_scale_v1` and `wp_viewporter` the buffer is drawn at the exact
//! scale (1.25 → 800 × 550 for 640 × 440) and the viewport maps it back to the logical
//! size: sharp text and no more pixels than needed. Without them, the integer
//! `wl_surface` buffer scale is the fallback.

/// The scale the window is drawn at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    /// `wl_surface.set_buffer_scale`.
    Integer(u32),
    /// In 120ths, as `wp_fractional_scale_v1` sends it; the buffer scale stays 1.
    Fractional(u32),
}

impl Scale {
    /// The fractional scale when the compositor sent one and a viewport exists,
    /// otherwise the preferred integer buffer scale.
    pub fn choose(fractional: Option<u32>, has_viewport: bool, integer: u32) -> Scale {
        match fractional.filter(|&scale| scale > 0 && has_viewport) {
            Some(scale) => Scale::Fractional(scale),
            None => Scale::Integer(integer.max(1)),
        }
    }

    pub fn pixels_per_point(self) -> f32 {
        match self {
            Scale::Integer(scale) => scale as f32,
            Scale::Fractional(scale) => scale as f32 / 120.0,
        }
    }

    /// The buffer size in pixels for a logical size, rounded half up as the protocol
    /// recommends.
    pub fn buffer_size(self, logical: (u32, u32)) -> (u32, u32) {
        let size = |length: u32| match self {
            Scale::Integer(scale) => length.saturating_mul(scale),
            Scale::Fractional(scale) => {
                u32::try_from((u64::from(length) * u64::from(scale) + 60) / 120).unwrap_or(u32::MAX)
            }
        };
        (size(logical.0), size(logical.1))
    }

    /// The `wl_surface` buffer scale this mode needs.
    fn buffer_scale(self) -> u32 {
        match self {
            Scale::Integer(scale) => scale,
            Scale::Fractional(_) => 1,
        }
    }
}

/// What the compositor was last told about the buffer scale, so changes are sent once.
#[derive(Debug)]
pub struct BufferScale {
    sent: u32,
}

impl Default for BufferScale {
    /// A new surface has buffer scale 1 until told otherwise.
    fn default() -> BufferScale {
        BufferScale { sent: 1 }
    }
}

impl BufferScale {
    /// The buffer scale to send for `scale`, if it differs from what was sent.
    pub fn update(&mut self, scale: Scale) -> Option<i32> {
        let wanted = scale.buffer_scale();
        if wanted == self.sent {
            return None;
        }
        self.sent = wanted;
        i32::try_from(wanted).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_fractional_scale_when_it_can_be_used() {
        assert_eq!(Scale::choose(Some(150), true, 2), Scale::Fractional(150));
        assert_eq!(Scale::choose(Some(150), false, 2), Scale::Integer(2));
        assert_eq!(Scale::choose(None, true, 2), Scale::Integer(2));
        assert_eq!(Scale::choose(None, true, 0), Scale::Integer(1));
        assert_eq!(Scale::choose(Some(0), true, 1), Scale::Integer(1));
    }

    #[test]
    fn sizes_buffers_for_the_scale() {
        // 180/120 = 1.5, 150/120 = 1.25.
        assert_eq!(Scale::Fractional(180).buffer_size((640, 440)), (960, 660));
        assert_eq!(Scale::Fractional(180).pixels_per_point(), 1.5);
        // 1.25 × 641 = 801.25 → 801; halves round up: 1.25 × 2 = 2.5 → 3.
        assert_eq!(Scale::Fractional(150).buffer_size((641, 2)), (801, 3));
        assert_eq!(Scale::Integer(2).buffer_size((640, 440)), (1280, 880));
        assert_eq!(Scale::Integer(2).pixels_per_point(), 2.0);
    }

    /// The window was twice too big at scale 1.25: niri said "buffer scale 2" before the
    /// first frame, the shell started out believing 2 was already set, and so never
    /// sent it; a 1280 × 880 buffer then counted as 1280 × 880 logical pixels.
    #[test]
    fn a_scale_known_before_the_first_frame_is_still_sent() {
        let mut sent = BufferScale::default();
        assert_eq!(sent.update(Scale::Integer(2)), Some(2));
        assert_eq!(sent.update(Scale::Integer(2)), None);
        assert_eq!(sent.update(Scale::Fractional(180)), Some(1));
        assert_eq!(sent.update(Scale::Fractional(150)), None);
        assert_eq!(BufferScale::default().update(Scale::Integer(1)), None);
    }
}
