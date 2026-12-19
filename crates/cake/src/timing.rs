//! `Server-Timing` for the cake shop (`cake serve ui`): each response says where its time went, so
//! a slow page names its slow stage in the browser's network panel and in RUM. A request runs on
//! one thread (ui.rs `serve`), so the stages are a thread-local list that `begin` clears.
//! Stages: `git` (rev-parse and diff in a wip's clone), `cake` (waiting on a shared cake verb or
//! its cached answer), then `render` (the rest) and `total`.

use std::cell::RefCell;
use std::time::{Duration, Instant};

type Stages = Option<(Instant, Vec<(&'static str, Duration)>)>;

thread_local! {
    static STAGES: RefCell<Stages> = const { RefCell::new(None) };
}

/// A new request on this thread: the clock starts and the stages are cleared.
pub fn begin() {
    STAGES.with(|s| *s.borrow_mut() = Some((Instant::now(), Vec::new())));
}

/// Time a stage until it is dropped. Outside a request (a background run) it records nothing.
pub struct Stage(&'static str, Instant);

impl Stage {
    pub fn new(name: &'static str) -> Stage {
        Stage(name, Instant::now())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let d = self.1.elapsed();
        STAGES.with(|s| {
            if let Some((_, v)) = s.borrow_mut().as_mut() {
                v.push((self.0, d));
            }
        });
    }
}

/// This request's `Server-Timing: ...\r\n` header line, or nothing outside a request.
pub fn header_line() -> String {
    STAGES.with(|s| match s.borrow().as_ref() {
        Some((start, v)) => format!("Server-Timing: {}\r\n", header(v, start.elapsed())),
        None => String::new(),
    })
}

/// Each stage summed, in the order first seen, then `render` (the time no stage took) and `total`.
pub fn header(stages: &[(&'static str, Duration)], total: Duration) -> String {
    let mut sums: Vec<(&str, Duration)> = Vec::new();
    for (name, d) in stages {
        match sums.iter_mut().find(|(n, _)| n == name) {
            Some((_, s)) => *s += *d,
            None => sums.push((name, *d)),
        }
    }
    let spent: Duration = sums.iter().map(|(_, d)| *d).sum();
    sums.push(("render", total.saturating_sub(spent)));
    sums.push(("total", total));
    sums.iter()
        .map(|(n, d)| format!("{n};dur={:.1}", d.as_secs_f64() * 1000.0))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_are_summed_in_order_then_render_and_total() {
        let ms = Duration::from_millis;
        let h = header(&[("git", ms(2)), ("cake", ms(30)), ("git", ms(3))], ms(40));
        assert_eq!(
            h,
            "git;dur=5.0, cake;dur=30.0, render;dur=5.0, total;dur=40.0"
        );
        assert_eq!(header(&[], ms(1)), "render;dur=1.0, total;dur=1.0");
    }

    #[test]
    fn a_stage_outside_a_request_records_nothing() {
        STAGES.with(|s| *s.borrow_mut() = None);
        drop(Stage::new("git"));
        assert_eq!(header_line(), "");
        begin();
        drop(Stage::new("git"));
        assert!(
            header_line().starts_with("Server-Timing: git;dur="),
            "{}",
            header_line()
        );
    }
}
