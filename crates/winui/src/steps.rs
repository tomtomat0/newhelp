//! A checklist with a marker for each step's state.

use crate::surface::StepState;
use crate::{Control, Window};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

// In DIPs.
const MARKER_SIZE: i32 = 18;
const ROW_HEIGHT: i32 = 32;
/// Between the marker and the label.
const GAP: i32 = 10;

const SPIN_INTERVAL: Duration = Duration::from_millis(80);
/// Degrees per tick.
const SPIN_STEP: i32 = 30;

/// A checklist: one row per label, each with a marker for its state. Screen readers
/// read the labels; the markers are decoration. Cloning gives another reference to
/// the same list.
#[derive(Clone)]
pub struct Steps(Rc<Inner>);

struct Inner {
    w: Window,
    /// Marker and label of each row.
    rows: Vec<(Control, Control)>,
    timer: usize,
    spinning: Cell<bool>,
}

impl Window {
    /// Adds a checklist at `x`, `y`, `cx` DIPs wide, one row of 32 DIPs for each of
    /// `labels`, all [`StepState::Todo`].
    pub fn steps(&self, x: i32, y: i32, cx: i32, labels: &[impl AsRef<str>]) -> Steps {
        let row = |(i, label): (usize, &_)| {
            let y = y + i as i32 * ROW_HEIGHT;
            let place = (x, y + (ROW_HEIGHT - MARKER_SIZE) / 2, MARKER_SIZE, MARKER_SIZE);
            let marker = self.add_marker(place);
            let left = MARKER_SIZE + GAP;
            let label = self.label(x + left, y, cx - left, ROW_HEIGHT, AsRef::as_ref(label));
            label.set_single_line(true);
            (marker, label)
        };
        let rows = labels.iter().enumerate().map(row).collect();
        Steps(Rc::new(Inner { w: self.clone(), rows, timer: self.new_timer_id(), spinning: Cell::new(false) }))
    }
}

impl Steps {
    /// Sets the state of step `i`; an index outside the list is ignored. The spinners
    /// of running steps turn on a timer that stops once no step is running.
    pub fn set(&self, i: usize, state: StepState) {
        let Some((marker, _)) = self.0.rows.get(i) else { return };
        marker.0.mark.set(state);
        marker.0.angle.set(0);
        marker.redraw();
        self.sync_timer();
    }

    /// The state of step `i` ([`StepState::Todo`] for an index outside the list).
    pub fn state(&self, i: usize) -> StepState {
        self.0.rows.get(i).map_or(StepState::Todo, |(marker, _)| marker.0.mark.get())
    }

    /// The number of steps.
    pub fn len(&self) -> usize {
        self.0.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.rows.is_empty()
    }

    /// Shows or hides every row.
    pub fn show(&self, on: bool) {
        for (marker, label) in &self.0.rows {
            marker.show(on);
            label.show(on);
        }
    }

    fn running(&self) -> impl Iterator<Item = &Control> {
        self.0.rows.iter().map(|(marker, _)| marker).filter(|m| m.0.mark.get() == StepState::Running)
    }

    /// Starts the spinner timer when a step runs and stops it when none does.
    fn sync_timer(&self) {
        let run = self.running().next().is_some();
        if self.0.spinning.replace(run) == run {
            return;
        }
        if run {
            let steps = self.clone();
            self.0.w.set_timer(self.0.timer, SPIN_INTERVAL, move || steps.tick());
        } else {
            self.0.w.kill_timer(self.0.timer);
        }
    }

    /// Turns every running spinner one step.
    fn tick(&self) {
        for m in self.running() {
            m.0.angle.set((m.0.angle.get() + SPIN_STEP) % 360);
            m.redraw();
            m.update_now();
        }
    }

    #[cfg(test)]
    pub(crate) fn spinner(&self) -> (bool, i32) {
        (self.0.spinning.get(), self.running().next().map_or(0, |m| m.0.angle.get()))
    }
}
