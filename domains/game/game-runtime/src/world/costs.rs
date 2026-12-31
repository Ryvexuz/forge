//! Where the time of a game goes: the parts of a step, and the hooks of every script.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use game_script::{ScriptCost, thread_time};

/// Lines about scripts in a report. The rest hardly matters.
const MOST_SCRIPTS: usize = 8;
/// The longest steps whose parts are kept, to say what a hitch was.
const MOST_LONG: usize = 5;

/// Counts while a game runs. Without it, a step only asks whether it is there.
#[derive(Debug, Default)]
pub(super) struct Costs {
    /// Counts for how long this thread had a processor, not what the clock says.
    own: bool,
    parts: Vec<(&'static str, Duration)>,
    steps: Vec<Duration>,
    /// The parts of the step that is being counted.
    step: Vec<(&'static str, Duration)>,
    longest: Vec<LongStep>,
}

/// What one of the longest steps cost.
#[derive(Clone, Debug, PartialEq)]
pub struct LongStep {
    /// Which of the counted steps it was, the first being 1.
    pub step: usize,
    pub time: Duration,
    /// The most expensive first.
    pub parts: Vec<(&'static str, Duration)>,
}

fn add(parts: &mut Vec<(&'static str, Duration)>, part: &'static str, time: Duration) {
    match parts.iter_mut().find(|(name, _)| *name == part) {
        Some((_, sum)) => *sum += time,
        None => parts.push((part, time)),
    }
}

/// A step, or none when nobody wants to know.
#[derive(Clone, Copy)]
pub(super) struct Lap {
    since: Instant,
    begin: Duration,
    last: Duration,
}

impl Costs {
    pub(super) fn new(own: bool) -> Self {
        Self {
            own,
            ..Self::default()
        }
    }

    /// What there is so far. Goes on from nothing.
    pub(super) fn take(&mut self) -> Self {
        let own = self.own;
        std::mem::replace(self, Self::new(own))
    }

    /// What happened since the last call for this step belongs to `part`.
    pub(super) fn lap(costs: &mut Option<Self>, lap: &mut Option<Lap>, part: &'static str) {
        let Some(costs) = costs else {
            return;
        };
        let own = costs.own;
        let now = |since: Instant| {
            let own = own.then(thread_time).flatten();
            own.unwrap_or_else(|| since.elapsed())
        };
        // The first call of a step only looks at the clock.
        let Some(lap) = lap else {
            costs.step.clear();
            let since = Instant::now();
            let begin = now(since);
            *lap = Some(Lap {
                since,
                begin,
                last: begin,
            });
            return;
        };
        let now = now(lap.since);
        let passed = now - std::mem::replace(&mut lap.last, now);
        add(&mut costs.parts, part, passed);
        add(&mut costs.step, part, passed);
    }

    /// So much of the time that belongs to `from` was for `part`.
    pub(super) fn split(costs: &mut Option<Self>, from: &str, part: &'static str, time: Duration) {
        let Some(costs) = costs else {
            return;
        };
        for parts in [&mut costs.parts, &mut costs.step] {
            let whole = parts.iter_mut().find(|(name, _)| *name == from);
            let Some((_, whole)) = whole.filter(|_| time > Duration::ZERO) else {
                continue;
            };
            let time = time.min(*whole);
            *whole -= time;
            add(parts, part, time);
        }
    }

    pub(super) fn end(costs: &mut Option<Self>, lap: Option<Lap>) {
        if let (Some(costs), Some(lap)) = (costs, lap) {
            let time = lap.last - lap.begin;
            costs.steps.push(time);
            let longer = costs.longest.partition_point(|long| long.time >= time);
            if longer < MOST_LONG {
                let mut parts = costs.step.clone();
                parts.sort_by_key(|(_, time)| std::cmp::Reverse(*time));
                let step = costs.steps.len();
                costs.longest.insert(longer, LongStep { step, time, parts });
                costs.longest.truncate(MOST_LONG);
            }
        }
    }

    pub(super) fn report(self, mut scripts: Vec<ScriptCost>) -> CostReport {
        let Self {
            mut parts,
            mut steps,
            longest,
            ..
        } = self;
        parts.sort_by_key(|(_, time)| std::cmp::Reverse(*time));
        scripts.sort_by_key(|cost| std::cmp::Reverse(cost.time));
        steps.sort();
        CostReport {
            steps,
            parts,
            scripts,
            longest,
        }
    }
}

/// What a number of steps cost, the most expensive first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CostReport {
    /// Each step, the shortest first.
    pub steps: Vec<Duration>,
    /// All steps together.
    pub parts: Vec<(&'static str, Duration)>,
    /// All steps together, and the frames between them. What the engine does when a script asks
    /// for it, such as a ray, counts here.
    pub scripts: Vec<ScriptCost>,
    /// The longest steps, the longest first.
    pub longest: Vec<LongStep>,
}

impl CostReport {
    /// The time that this share of the steps, from 0 to 1, did not exceed.
    pub fn step_at(&self, share: f64) -> Duration {
        let last = self.steps.len().saturating_sub(1);
        let at = (last as f64 * share.clamp(0.0, 1.0)) as usize;
        self.steps.get(at).copied().unwrap_or_default()
    }
}

/// What the corner of the window says while a game runs with numbers, twice a second.
#[derive(Debug)]
pub(super) struct Meter {
    since: Instant,
    frames: u32,
    longest: Duration,
    gpu: Option<f64>,
}

/// How long one set of numbers is shown.
const SHOWN: Duration = Duration::from_millis(500);
/// Parts and hooks that it names.
const NAMED: usize = 4;

impl Meter {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            since: now,
            frames: 0,
            longest: Duration::ZERO,
            gpu: None,
        }
    }

    /// Counts a frame that took this long, and the milliseconds of the GPU if they are known.
    /// Now and then there is something new to show.
    pub(super) fn frame(
        &mut self,
        now: Instant,
        took: Duration,
        gpu: Option<f64>,
        costs: impl FnOnce() -> CostReport,
    ) -> Option<String> {
        self.frames += 1;
        self.longest = self.longest.max(took);
        self.gpu = gpu.or(self.gpu);
        let passed = now - self.since;
        if passed < SHOWN {
            return None;
        }
        let mut text = format!(
            "{:.0} pictures a second, longest {:.1} ms",
            f64::from(self.frames) / passed.as_secs_f64(),
            ms(self.longest)
        );
        if let Some(gpu) = self.gpu {
            let _ = write!(text, "\nGPU {gpu:.1} ms");
        }
        let costs = costs();
        let _ = write!(
            text,
            "\nstep {:.2} ms, longest {:.2} ms",
            ms(costs.step_at(0.5)),
            ms(costs.step_at(1.0))
        );
        let count = costs.steps.len().max(1) as f64;
        for (part, time) in costs.parts.iter().take(NAMED) {
            let _ = write!(text, "\n  {:.2} ms {part}", ms(*time) / count);
        }
        for cost in costs.scripts.iter().take(NAMED) {
            let each = ms(cost.time) / count;
            let _ = write!(text, "\n  {each:.2} ms {} {}", cost.script, cost.hook);
        }
        *self = Self {
            gpu: self.gpu,
            ..Self::new(now)
        };
        Some(text)
    }
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

impl std::fmt::Display for CostReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.steps.len();
        write!(
            f,
            "{count} steps: median {:.2} ms, 95 % below {:.2} ms, longest {:.2} ms",
            ms(self.step_at(0.5)),
            ms(self.step_at(0.95)),
            ms(self.step_at(1.0))
        )?;
        let each = |time: Duration| ms(time) / count.max(1) as f64;
        for (part, time) in &self.parts {
            write!(f, "\n  {:6.3} ms  {part}", each(*time))?;
        }
        for cost in self.scripts.iter().take(MOST_SCRIPTS) {
            write!(
                f,
                "\n  {:6.3} ms  {} {}, {:.1} calls",
                each(cost.time),
                cost.script,
                cost.hook,
                f64::from(cost.calls) / count.max(1) as f64
            )?;
        }
        let rest = self.scripts.iter().skip(MOST_SCRIPTS);
        let rest: Duration = rest.map(|cost| cost.time).sum();
        if rest > Duration::ZERO {
            write!(f, "\n  {:6.3} ms  other hooks of scripts", each(rest))?;
        }
        if !self.longest.is_empty() {
            write!(f, "\nthe longest steps:")?;
        }
        for long in &self.longest {
            write!(f, "\n  step {}: {:.2} ms", long.step, ms(long.time))?;
            // What hardly matters is left out.
            let parts = long.parts.iter().filter(|(_, time)| ms(*time) >= 0.05);
            for (index, (part, time)) in parts.enumerate() {
                let before = if index == 0 { " =" } else { "," };
                write!(f, "{before} {part} {:.2}", ms(*time))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cost(script: &str, micros: u64, calls: u32) -> ScriptCost {
        ScriptCost {
            script: script.to_owned(),
            hook: "fixed_update",
            calls,
            time: Duration::from_micros(micros),
        }
    }

    #[test]
    fn reports_name_the_most_expensive_first() {
        let costs = Costs {
            parts: vec![
                ("menus", Duration::from_micros(20)),
                ("physics", Duration::from_millis(2)),
            ],
            steps: [3, 1, 2, 9].map(Duration::from_millis).to_vec(),
            ..Costs::default()
        };
        let report = costs.report(vec![cost("a.luau", 40, 4), cost("b.luau", 400, 8)]);
        let text = report.to_string();
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        assert_eq!(
            lines,
            [
                "4 steps: median 2.00 ms, 95 % below 3.00 ms, longest 9.00 ms",
                "0.500 ms  physics",
                "0.005 ms  menus",
                "0.100 ms  b.luau fixed_update, 2.0 calls",
                "0.010 ms  a.luau fixed_update, 1.0 calls",
            ]
        );
        assert_eq!(CostReport::default().step_at(0.5), Duration::ZERO);
    }

    #[test]
    fn a_part_can_be_split() {
        let ms = Duration::from_millis;
        let mut costs = Some(Costs {
            parts: vec![("loading", ms(5))],
            ..Costs::default()
        });
        for time in [0, 2, 1, 9] {
            Costs::split(&mut costs, "loading", "ground", ms(time));
        }
        Costs::split(&mut costs, "nothing", "ground", ms(1));
        let parts = costs.unwrap().parts;
        assert_eq!(parts, [("loading", ms(0)), ("ground", ms(5))]);
    }

    #[test]
    fn the_longest_steps_say_what_each_part_cost() {
        let mut costs = Some(Costs::default());
        for step in 1..=20u64 {
            let mut lap = None;
            Costs::lap(&mut costs, &mut lap, "");
            // Steps 7 and 13 are slower than the others.
            let slow = if step == 7 {
                30
            } else if step == 13 {
                20
            } else {
                1
            };
            std::thread::sleep(Duration::from_millis(slow));
            Costs::lap(&mut costs, &mut lap, "physics");
            Costs::lap(&mut costs, &mut lap, "navigation");
            Costs::end(&mut costs, lap);
        }
        let report = costs.unwrap_or_default().report(Vec::new());
        assert_eq!(report.longest.len(), MOST_LONG);
        assert_eq!((report.longest[0].step, report.longest[1].step), (7, 13));
        assert_eq!(report.longest[0].parts[0].0, "physics");
        assert!(report.longest[0].time >= Duration::from_millis(30));
        let text = report.to_string();
        let long = text.lines().find(|line| line.starts_with("  step 7: "));
        assert!(
            long.is_some_and(|line| line.contains(" = physics ")),
            "{text}"
        );
    }

    #[test]
    fn time_in_which_a_thread_waits_is_not_its_own() {
        if thread_time().is_none() {
            return;
        }
        let mut costs = Some(Costs::new(true));
        let mut lap = None;
        Costs::lap(&mut costs, &mut lap, "");
        std::thread::sleep(Duration::from_millis(50));
        Costs::lap(&mut costs, &mut lap, "waits");
        let began = thread_time();
        while thread_time().zip(began).map(|(now, began)| now - began)
            < Some(Duration::from_millis(5))
        {}
        Costs::lap(&mut costs, &mut lap, "works");
        let parts = costs.unwrap().parts;
        assert_eq!((parts[0].0, parts[1].0), ("waits", "works"));
        assert!(parts[0].1 < Duration::from_millis(5), "{parts:?}");
        assert!(parts[1].1 >= Duration::from_millis(5), "{parts:?}");
    }

    #[test]
    fn the_corner_changes_twice_a_second() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        let frame = Duration::from_millis(20);
        let mut shown = Vec::new();
        for i in 1..=100 {
            let gpu = (i == 1).then_some(7.0);
            shown.extend(meter.frame(start + frame * i, frame, gpu, CostReport::default));
        }
        assert_eq!(shown.len(), 4);
        for text in shown {
            assert!(
                text.starts_with("50 pictures a second, longest 20.0 ms\nGPU 7.0 ms\nstep "),
                "{text}"
            );
        }
    }
}
