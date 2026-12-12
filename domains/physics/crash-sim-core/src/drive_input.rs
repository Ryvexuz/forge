use crate::Sim;
/// One line of a script, with its line number in the file (blank lines count).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub number: usize,
    pub t: f64,
    pub throttle: f64,
    pub brake: f64,
    pub steer: f64,
}

/// A parsed input script: at least one line, times strictly increasing from 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Script {
    pub lines: Vec<Line>,
}

/// The one parser of input lines, fed a line at a time: `Script::parse` (a file) and `live` (a
/// pipe) both use it, so a line is accepted or refused the same way in both. It holds what the
/// rules need from the lines before: the line number and the previous time.
#[derive(Clone, Debug, Default)]
pub struct LineParser {
    /// Lines fed so far (blank lines count): the number of the next line is this plus 1.
    pub fed: usize,
    last_t: Option<f64>,
}

impl LineParser {
    pub fn new() -> LineParser {
        LineParser::default()
    }

    /// Feed the next line, without its `\n`. `Ok(None)` for a blank line; the error names the line.
    pub fn feed(&mut self, raw: &str) -> Result<Option<Line>, String> {
        self.fed += 1;
        let number = self.fed;
        if raw.contains('\r') {
            return Err(format!(
                "input line {number}: a carriage return is not allowed (lines end with \\n only)"
            ));
        }
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let f: Vec<&str> = raw.split_whitespace().collect();
        if f.len() != 4 {
            return Err(format!("input line {number}: a line is `t throttle brake steer`, found {} fields in `{raw}`", f.len()));
        }
        let mut v = [0.0_f64; 4];
        for (k, x) in f.iter().enumerate() {
            v[k] = x
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("input line {number}: `{x}` is not a finite number"))?;
        }
        let [t, throttle, brake, steer] = v;
        if t < 0.0 {
            return Err(format!("input line {number}: time {t} is below 0"));
        }
        match self.last_t {
            None if t != 0.0 => {
                return Err(format!(
                    "input line {number}: the first line must be at t = 0, found t = {t}"
                ));
            }
            Some(prev) if t <= prev => {
                return Err(format!("input line {number}: time {t} is not above the previous line's time {prev} (times must strictly increase)"));
            }
            _ => {}
        }
        if !(-1.0..=1.0).contains(&throttle) {
            return Err(format!(
                "input line {number}: throttle {throttle} must be from -1 to 1"
            ));
        }
        if !(0.0..=1.0).contains(&brake) {
            return Err(format!(
                "input line {number}: brake {brake} must be from 0 to 1"
            ));
        }
        if !(-1.0..=1.0).contains(&steer) {
            return Err(format!(
                "input line {number}: steer {steer} must be from -1 to 1"
            ));
        }
        self.last_t = Some(t);
        Ok(Some(Line {
            number,
            t,
            throttle,
            brake,
            steer,
        }))
    }
}

impl Script {
    /// Parse `text`. The error names the line (`input line N: ...`).
    pub fn parse(text: &str) -> Result<Script, String> {
        let mut lines: Vec<Line> = Vec::new();
        let mut parser = LineParser::new();
        let mut pieces: Vec<&str> = text.split('\n').collect();
        // `a\nb\n` splits into a, b and an empty last piece that is not a line.
        if pieces.last() == Some(&"") {
            pieces.pop();
        }
        for raw in pieces {
            if let Some(line) = parser.feed(raw)? {
                lines.push(line);
            }
        }
        if lines.is_empty() {
            return Err("input: the file has no line (a script needs at least `0 <throttle> <brake> <steer>`)".into());
        }
        Ok(Script { lines })
    }

    /// The lines, in file order.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// The time of the last line (s): where a run with no `--duration` ends.
    pub fn t_last(&self) -> f64 {
        self.lines[self.lines.len() - 1].t
    }

    /// The line in force at time `t` (s): the last one with time <= t, within `tol`.
    pub fn line_at(&self, t: f64, tol: f64) -> &Line {
        let n = self.lines.partition_point(|l| l.t <= t + tol);
        &self.lines[n.saturating_sub(1)]
    }

    /// Check every line against the car (a throttle line needs a driven wheel, and so on), so a
    /// line the car cannot obey is an error naming it before the run, not a silent no-op.
    pub fn check_for(&self, car: &crate::vehicle::Car) -> Result<(), String> {
        let mut probe = car.clone();
        for l in &self.lines {
            probe
                .set_controls(l.throttle, l.brake, l.steer)
                .map_err(|e| format!("input line {}: {e}", l.number))?;
        }
        Ok(())
    }

    /// Put the line in force at `t` onto `sim`'s car.
    pub fn apply(&self, sim: &mut Sim, t: f64, tol: f64) -> Result<(), String> {
        let l = *self.line_at(t, tol);
        match sim.car.as_mut() {
            Some(car) => car
                .set_controls(l.throttle, l.brake, l.steer)
                .map_err(|e| format!("input line {}: {e}", l.number)),
            None => Err("internal: an input script was given to a sim with no car".into()),
        }
    }
}
