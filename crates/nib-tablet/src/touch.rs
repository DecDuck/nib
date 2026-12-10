//! Touch gesture recogniser (panel pixels in, gestures out).
//!
//! - **Tap**: down and up without moving more than [`SLOP`]. Delivered to
//!   Slint as press + release together on finger-up, so no pressed state is
//!   ever rendered (AGENTS.md rule 1).
//! - **Drag**: moved past [`SLOP`]; delivered to Slint as press, moves and
//!   release, so `Flickable`s scroll.
//! - **Scroll**: with the notebook's move tool on, a drag that started on the
//!   canvas scrolls (or, on an endless canvas, pans) the page instead of going
//!   to Slint.
//! - **Palm**: with the move tool off, a touch on the canvas is taken for the
//!   hand resting on the glass and does nothing, so writing never scrolls.
//! - **Swipe down** from the top [`EDGE`]: opens the quick-actions dropdown,
//!   on any page, apps included (palms too: the canvas fills the screen).

/// Movement (panel px) before a touch stops being a tap. Fingers wobble.
pub const SLOP: f32 = 24.0;
/// Touches starting this close to the top edge can be a swipe down.
pub const EDGE: f32 = 80.0;
/// Downward travel that completes a swipe from the edge.
pub const SWIPE: f32 = 160.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    Tap { x: f32, y: f32 },
    /// The drag's first movement: press at `from`, then move to `to`.
    DragStart { from: (f32, f32), to: (f32, f32) },
    DragMove { x: f32, y: f32 },
    DragEnd { x: f32, y: f32 },
    /// Scroll the page by (`dx`, `dy`) (positive = content moves left / up).
    Scroll { dx: f32, dy: f32 },
    ScrollEnd,
    SwipeDown,
}

/// What a finger landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// Chrome: taps and drags go to Slint.
    Ui,
    /// The notebook canvas with the move tool on: drags scroll it.
    Scroll,
    /// The notebook canvas with the move tool off: ignored (palm rejection).
    Palm,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum State {
    #[default]
    Idle,
    Pending { x: f32, y: f32, edge: bool, on: Surface, far: bool },
    Drag,
    Scroll { x: f32, y: f32 },
    /// Gesture finished early (swipe); ignore the rest of this touch.
    Done,
}

#[derive(Debug, Default)]
pub struct Touch {
    state: State,
}

impl Touch {
    /// Finger down on `on`.
    pub fn down(&mut self, x: f32, y: f32, on: Surface) {
        self.state = State::Pending { x, y, edge: y < EDGE, on, far: false };
    }

    pub fn moved(&mut self, x: f32, y: f32) -> Option<Gesture> {
        match self.state {
            State::Pending { x: x0, y: y0, edge, on, far } => {
                let (dx, dy) = (x - x0, y - y0);
                if edge && dy > SWIPE {
                    self.state = State::Done;
                    return Some(Gesture::SwipeDown);
                }
                if dx.hypot(dy) < SLOP && !far {
                    return None;
                }
                // Heading down from the edge: wait to see if it is a swipe.
                if edge && dy > dx.abs() {
                    self.state = State::Pending { x: x0, y: y0, edge, on, far: true };
                    return None;
                }
                match on {
                    Surface::Scroll => {
                        self.state = State::Scroll { x, y };
                        Some(Gesture::Scroll { dx: x0 - x, dy: y0 - y })
                    }
                    Surface::Ui => {
                        self.state = State::Drag;
                        Some(Gesture::DragStart { from: (x0, y0), to: (x, y) })
                    }
                    Surface::Palm => {
                        self.state = State::Done;
                        None
                    }
                }
            }
            State::Drag => Some(Gesture::DragMove { x, y }),
            State::Scroll { x: lx, y: ly } => {
                self.state = State::Scroll { x, y };
                Some(Gesture::Scroll { dx: lx - x, dy: ly - y })
            }
            State::Idle | State::Done => None,
        }
    }

    pub fn up(&mut self, x: f32, y: f32) -> Option<Gesture> {
        match std::mem::take(&mut self.state) {
            State::Pending { on: Surface::Palm, .. } => None,
            State::Pending { x, y, far: false, .. } => Some(Gesture::Tap { x, y }),
            State::Drag => Some(Gesture::DragEnd { x, y }),
            State::Scroll { .. } => Some(Gesture::ScrollEnd),
            State::Pending { .. } | State::Idle | State::Done => None,
        }
    }

    /// The touch was lost (palm rejection, pen came in range).
    pub fn cancel(&mut self, x: f32, y: f32) -> Option<Gesture> {
        match std::mem::take(&mut self.state) {
            State::Drag => Some(Gesture::DragEnd { x, y }),
            State::Scroll { .. } => Some(Gesture::ScrollEnd),
            _ => None,
        }
    }

    /// A drag or scroll is in progress.
    pub fn is_moving(&self) -> bool {
        matches!(self.state, State::Drag | State::Scroll { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_wobble_is_still_a_tap() {
        let mut t = Touch::default();
        t.down(500.0, 500.0, Surface::Ui);
        assert_eq!(t.moved(510.0, 505.0), None);
        assert_eq!(t.up(510.0, 505.0), Some(Gesture::Tap { x: 500.0, y: 500.0 }));
    }

    #[test]
    fn drag_goes_to_slint() {
        let mut t = Touch::default();
        t.down(500.0, 900.0, Surface::Ui);
        assert_eq!(t.moved(500.0, 850.0), Some(Gesture::DragStart { from: (500.0, 900.0), to: (500.0, 850.0) }));
        assert!(t.is_moving());
        assert_eq!(t.moved(500.0, 800.0), Some(Gesture::DragMove { x: 500.0, y: 800.0 }));
        assert_eq!(t.up(500.0, 800.0), Some(Gesture::DragEnd { x: 500.0, y: 800.0 }));
        assert!(!t.is_moving());
    }

    #[test]
    fn drag_on_canvas_scrolls_the_page_with_the_move_tool() {
        let mut t = Touch::default();
        t.down(500.0, 900.0, Surface::Scroll);
        assert_eq!(t.moved(490.0, 860.0), Some(Gesture::Scroll { dx: 10.0, dy: 40.0 }));
        assert_eq!(t.moved(530.0, 880.0), Some(Gesture::Scroll { dx: -40.0, dy: -20.0 }));
        assert_eq!(t.up(530.0, 880.0), Some(Gesture::ScrollEnd));
    }

    #[test]
    fn palms_on_the_canvas_do_nothing() {
        let mut t = Touch::default();
        t.down(500.0, 900.0, Surface::Palm);
        assert_eq!(t.moved(450.0, 700.0), None, "no scroll");
        assert!(!t.is_moving());
        assert_eq!(t.moved(400.0, 600.0), None);
        assert_eq!(t.up(400.0, 600.0), None);
        t.down(500.0, 900.0, Surface::Palm);
        assert_eq!(t.up(500.0, 900.0), None, "no tap either");
        // But the quick-actions swipe still works over the canvas.
        t.down(800.0, 20.0, Surface::Palm);
        t.moved(800.0, 60.0);
        assert_eq!(t.moved(805.0, 200.0), Some(Gesture::SwipeDown));
    }

    #[test]
    fn swipe_down_from_the_top() {
        let mut t = Touch::default();
        t.down(800.0, 20.0, Surface::Scroll);
        assert_eq!(t.moved(805.0, 60.0), None, "might still become a swipe");
        assert_eq!(t.moved(810.0, 200.0), Some(Gesture::SwipeDown));
        assert_eq!(t.moved(810.0, 400.0), None);
        assert_eq!(t.up(810.0, 400.0), None);
        // A short pull from the edge that gives up is neither tap nor swipe.
        t.down(800.0, 20.0, Surface::Ui);
        t.moved(800.0, 100.0);
        assert_eq!(t.up(800.0, 100.0), None);
        // Sideways from the edge is an ordinary drag.
        t.down(800.0, 20.0, Surface::Ui);
        assert!(matches!(t.moved(700.0, 30.0), Some(Gesture::DragStart { .. })));
    }
}
