//! Offline timeline for a single frame of Chrome complete events.
//! cargo run --offline -p foundation --example view_trace -- FRAME.json
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options};
use std::io::Read;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const WIDTH: usize = 48;

struct Span<'a> {
    pid: u64,
    tid: u64,
    name: &'a str,
    start: f64,
    duration: f64,
}

fn view(input: &str) -> Result<String, String> {
    let root = parse_json_with_options(input, JsonOptions::strict(MAX_BYTES, 8))
        .map_err(|e| e.to_string())?;
    let events = root
        .get("traceEvents")
        .and_then(JsonValue::as_array)
        .ok_or("missing traceEvents")?;
    if !(1..=4096).contains(&events.len()) {
        return Err("expected 1 to 4096 complete events".into());
    }
    let mut spans = Vec::new();
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for (i, event) in events.iter().enumerate() {
        if event.get("ph").and_then(JsonValue::as_str) != Some("X") {
            return Err(format!("event {i} is not a complete span"));
        }
        let missing = |key: &str| format!("event {i} needs a valid {key}");
        let get_id = |key: &str| {
            event
                .get(key)
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| missing(key))
        };
        let get_time = |key: &str| {
            event
                .get(key)
                .and_then(JsonValue::as_f64)
                .ok_or_else(|| missing(key))
        };
        let start = get_time("ts")?;
        let duration = get_time("dur")?;
        let end = start + duration;
        if duration < 0. || !end.is_finite() {
            return Err(format!("invalid timing on event {i}"));
        }
        min = min.min(start);
        max = max.max(end);
        spans.push(Span {
            pid: get_id("pid")?,
            tid: get_id("tid")?,
            start,
            duration,
            name: event
                .get("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| missing("name"))?,
        });
    }
    spans.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then_with(|| b.duration.total_cmp(&a.duration))
    });
    let range = max - min;
    if !range.is_finite() {
        return Err("timestamps too far apart".into());
    }
    let column = |t: f64| {
        if range == 0. {
            0.
        } else {
            (t - min) / range * WIDTH as f64
        }
    };
    let mut output = String::from(
        " process/thread  start (us)    span (us)   timeline                                          label\n",
    );
    for span in spans {
        let left = (column(span.start) as usize).min(WIDTH - 1);
        let right = column(span.start + span.duration).ceil() as usize;
        let width = (right - left).max(1);
        output.push_str(&format!(
            "{:>7}/{:<7} {:>11.3} {:>12.3}   {}{}{}  {:?}\n",
            span.pid,
            span.tid,
            span.start,
            span.duration,
            " ".repeat(left),
            "#".repeat(width),
            " ".repeat(WIDTH - left - width),
            span.name
        ));
    }
    Ok(output)
}

fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().filter(|_| args.next().is_none()) else {
        return Err("usage: view_trace FRAME.json".into());
    };
    let mut data = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_string(&mut data))
        .map_err(|e| e.to_string())?;
    print!("{}", view(&data)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const DATA: &str = r#"{"traceEvents":[{"name":"late\nline","ph":"X","pid":2,"tid":4,"ts":6,"dur":0},{"name":"frame","ph":"X","pid":2,"tid":3,"ts":-2,"dur":10}]}"#;
    #[test]
    fn chronological_lanes_keep_untrusted_names_on_one_line() {
        let display = view(DATA).unwrap();
        let rows: Vec<_> = display.lines().collect();
        assert_eq!(rows.len(), 3);
        assert!(rows[1].contains("2/3") && rows[1].ends_with("\"frame\""));
        assert!(rows[2].contains("2/4") && rows[2].ends_with("\"late\\nline\""));
        assert_eq!(rows[1].matches('#').count(), super::WIDTH);
        assert_eq!(rows[2].matches('#').count(), 1);
        assert_eq!(rows[2].find('#').unwrap() - rows[1].find('#').unwrap(), 38);
    }
    #[test]
    fn rejects_partial_timings_and_unsupported_phases() {
        for bad in [
            DATA.replace("\"dur\":10", "\"dur\":-1"),
            DATA.replace("\"dur\":10", "\"dur\":0,\"dur\":1"),
            DATA.replace("\"tid\":3,", ""),
            DATA.replace("\"X\"", "\"B\""),
            DATA.replace("\"ts\":6", "\"ts\":\"6\""),
        ] {
            assert!(view(&bad).is_err(), "{bad}");
        }
    }
}
