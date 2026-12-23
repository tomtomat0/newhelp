//! The markers of a checklist.

use super::buttons::inset;
use super::control::Control;
use super::draw::{buffered, fill_ellipse, fill_solid, pt, stroke_arc, stroke_lines};
use crate::surface::StepState;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::HDC;

impl Control {
    /// Draws a step's marker.
    pub(crate) fn paint_marker(&self, hdc: HDC, r: &RECT) {
        let w = self.window();
        let p = w.palette();
        buffered(hdc, r, |dc, full| {
            fill_solid(dc, &full, self.back_color(&p));
            let k = w.0.dpi.get() as f32 / 96.0;
            let (cx, cy) = ((full.left + full.right) as f32 / 2.0, (full.top + full.bottom) as f32 / 2.0);
            let at = |x: f32, y: f32| pt(cx + x * k, cy + y * k);
            // The mark's colour on the success and danger discs.
            let mark = if p.high_contrast { p.background } else { p.on_accent };
            let (ring, width) = (inset(&full, w.px(2)), w.px(2));
            match self.0.mark.get() {
                StepState::Done => {
                    fill_ellipse(dc, &full, p.success);
                    stroke_lines(dc, &[at(-4.25, 0.25), at(-1.25, 3.25), at(4.25, -3.0)], 1.75 * k, mark);
                }
                StepState::Failed => {
                    fill_ellipse(dc, &full, p.danger);
                    stroke_lines(dc, &[at(-3.5, -3.5), at(3.5, 3.5)], 1.75 * k, mark);
                    stroke_lines(dc, &[at(3.5, -3.5), at(-3.5, 3.5)], 1.75 * k, mark);
                }
                StepState::Running => stroke_arc(dc, &ring, self.0.angle.get() as f32, 270.0, width, p.accent),
                StepState::Todo => stroke_arc(dc, &ring, 0.0, 360.0, width, p.border),
            }
        });
    }
}
