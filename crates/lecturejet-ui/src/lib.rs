#![doc = "Terminal interaction and progress presentation ownership."]

use crossterm::event::Event;
use lecturejet_core::OutputTime;

pub fn is_input_event(event: &Event) -> bool {
    matches!(event, Event::Key(_))
}
pub fn progress_origin() -> OutputTime {
    OutputTime::from_nanos(0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressMode {
    Auto,
    Plain,
    Off,
}
