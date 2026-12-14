//! Numbers pulled from messages for the Plot tab: one time series per topic.

use std::collections::BTreeMap;

use egui_plot::PlotPoint;
use regex::Regex;

use crate::mqtt::Message;

/// How a value is pulled out of a payload.
enum Extractor {
    /// The trimmed payload is the number.
    Whole,
    Regex(Regex),
    /// A JSON path such as `$.sensors[0].temp`.
    Json(Vec<Step>),
}

/// One step of a JSON path: an object key, or an array index (negative
/// counts from the end).
#[derive(Debug, PartialEq)]
enum Step {
    Key(String),
    Index(i64),
}

/// Points kept per topic; the oldest go first.
const MAX_POINTS: usize = 500_000;

pub struct Series {
    /// Topic -> (unix seconds, value), in arrival order.
    pub lines: BTreeMap<String, Vec<PlotPoint>>,
    pattern: String,
    extractor: Extractor,
    /// Why the pattern can't be used, prefixed with its kind ("regex: …").
    pub pattern_error: Option<String>,
    pub points: u64,
    /// Messages with no number in them, and the last one's text (shortened).
    pub unparsed: u64,
    pub last_unparsed: Option<String>,
}

impl Series {
    pub fn new() -> Self {
        Self {
            lines: BTreeMap::new(),
            pattern: String::new(),
            extractor: Extractor::Whole,
            pattern_error: None,
            points: 0,
            unparsed: 0,
            last_unparsed: None,
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.points = 0;
        self.unparsed = 0;
        self.last_unparsed = None;
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Sets how values are found: a JSON path when it starts with `$`, else
    /// a regex (empty: the whole payload is the number). Clears the data,
    /// which no longer matches how it was extracted.
    pub fn set_pattern(&mut self, pattern: &str) {
        self.pattern = pattern.to_string();
        self.clear();
        let parsed = match pattern.trim() {
            "" => Ok(Extractor::Whole),
            p if p.starts_with('$') => parse_json_path(p).map(Extractor::Json).map_err(|e| format!("JSON path: {e}")),
            p => Regex::new(p).map(Extractor::Regex).map_err(|e| format!("regex: {e}")),
        };
        (self.extractor, self.pattern_error) = match parsed {
            Ok(x) => (x, None),
            Err(e) => (Extractor::Whole, Some(e)),
        };
    }

    /// The value in `payload`: at the JSON path, from the first capture
    /// group of the regex (or its whole match), or the trimmed payload itself.
    pub fn extract(&self, payload: &[u8]) -> Option<f64> {
        let text = std::str::from_utf8(payload).ok()?;
        let value = match &self.extractor {
            Extractor::Whole => text.trim().parse::<f64>().ok(),
            Extractor::Regex(re) => {
                let caps = re.captures(text)?;
                caps.get(1).or_else(|| caps.get(0))?.as_str().trim().parse::<f64>().ok()
            }
            Extractor::Json(path) => json_number(walk(&serde_json::from_str(text).ok()?, path)?),
        };
        value.filter(|v| v.is_finite())
    }

    /// Adds `msg` as a point, if it has a value.
    pub fn push(&mut self, msg: &Message) {
        if self.pattern_error.is_some() {
            return;
        }
        let Some(y) = self.extract(&msg.payload) else {
            self.unparsed += 1;
            let text = String::from_utf8_lossy(&msg.payload[..msg.payload.len().min(60)]).into_owned();
            self.last_unparsed = Some(text);
            return;
        };
        let x = msg.time.timestamp_micros() as f64 / 1e6;
        let line = self.lines.entry(msg.topic.clone()).or_default();
        line.push(PlotPoint::new(x, y));
        if line.len() > MAX_POINTS {
            line.drain(..MAX_POINTS / 10);
        }
        self.points += 1;
    }
}

/// Parses `$`, then any of `.key`, `['key']` / `["key"]` and `[index]`.
fn parse_json_path(path: &str) -> Result<Vec<Step>, String> {
    let mut rest = path.strip_prefix('$').ok_or("must start with $")?;
    let mut steps = Vec::new();
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[']).unwrap_or(r.len());
            if end == 0 {
                return Err(format!("missing key after '.' at '{rest}'"));
            }
            steps.push(Step::Key(r[..end].to_string()));
            rest = &r[end..];
        } else if let Some(r) = rest.strip_prefix('[') {
            let close = r.find(']').ok_or_else(|| format!("missing ']' in '{rest}'"))?;
            let inside = r[..close].trim();
            let quoted = ['\'', '"'].iter().find_map(|q| inside.strip_prefix(*q)?.strip_suffix(*q));
            let step = match quoted {
                Some(key) => Step::Key(key.to_string()),
                None => Step::Index(inside.parse().map_err(|_| format!("'[{inside}]' is neither an index nor a quoted key"))?),
            };
            steps.push(step);
            rest = &r[close + 1..];
        } else {
            return Err(format!("expected '.' or '[' at '{rest}'"));
        }
    }
    Ok(steps)
}

fn walk<'a>(mut value: &'a serde_json::Value, path: &[Step]) -> Option<&'a serde_json::Value> {
    for step in path {
        value = match step {
            Step::Key(k) => value.get(k)?,
            Step::Index(i) => {
                let items = value.as_array()?;
                let at = if *i < 0 { items.len().checked_sub(i.unsigned_abs() as usize)? } else { *i as usize };
                items.get(at)?
            }
        };
    }
    Some(value)
}

/// A number, a string holding one, or a boolean (1 or 0, to plot on/off).
fn json_number(value: &serde_json::Value) -> Option<f64> {
    match value {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        serde_json::Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// At most about `target` points from `points`, keeping each bucket's
/// lowest and highest value so spikes survive.
pub fn decimate(points: &[PlotPoint], target: usize) -> Vec<PlotPoint> {
    let buckets = (target / 2).max(1);
    if points.len() <= target {
        return points.to_vec();
    }
    let size = points.len().div_ceil(buckets);
    let mut out = Vec::with_capacity(buckets * 2);
    for chunk in points.chunks(size) {
        let lo = chunk.iter().min_by(|a, b| a.y.total_cmp(&b.y)).expect("chunk not empty");
        let hi = chunk.iter().max_by(|a, b| a.y.total_cmp(&b.y)).expect("chunk not empty");
        // In time order, so the line doesn't double back.
        let (first, second) = if lo.x <= hi.x { (lo, hi) } else { (hi, lo) };
        out.push(*first);
        if second.x != first.x || second.y != first.y {
            out.push(*second);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_numbers() {
        let mut s = Series::new();
        assert_eq!(s.extract(b" 21.5\n"), Some(21.5));
        assert_eq!(s.extract(b"-3e2"), Some(-300.0));
        assert_eq!(s.extract(b"warm"), None);
        assert_eq!(s.extract(b"NaN"), None);
        s.set_pattern(r#""temp":\s*([-\d.]+)"#);
        assert_eq!(s.extract(br#"{"temp": 19.25, "rh": 40}"#), Some(19.25));
        assert_eq!(s.extract(br#"{"rh": 40}"#), None);
        s.set_pattern(r"\d+");
        assert_eq!(s.extract(b"count=42 items"), Some(42.0), "whole match without a group");
        s.set_pattern("(");
        assert!(s.pattern_error.as_deref().is_some_and(|e| e.starts_with("regex:")));
    }

    #[test]
    fn extracts_json_paths() {
        let mut s = Series::new();
        let doc = br#"{"temp": 19.25, "on": true, "s": {"list": [1, "2.5", {"deep value": -4}]}, "big": 12345678901234567890}"#;
        for (path, want) in [
            ("$.temp", Some(19.25)),
            ("$.on", Some(1.0)),
            ("$.s.list[0]", Some(1.0)),
            ("$.s.list[1]", Some(2.5)),
            ("$['s'][\"list\"][-1]['deep value']", Some(-4.0)),
            ("$.big", Some(12345678901234567890.0)),
            ("$.s", None),
            ("$.missing", None),
            ("$.s.list[9]", None),
            ("$", None),
        ] {
            s.set_pattern(path);
            assert_eq!(s.pattern_error, None, "{path}");
            assert_eq!(s.extract(doc), want, "{path}");
        }
        s.set_pattern("$");
        assert_eq!(s.extract(b" 7 "), Some(7.0), "the whole document as a number");
        assert_eq!(s.extract(b"not json"), None);
        for bad in ["$.", "$[x]", "$[0", "$x"] {
            s.set_pattern(bad);
            assert!(s.pattern_error.as_deref().is_some_and(|e| e.starts_with("JSON path:")), "{bad}");
        }
    }

    #[test]
    fn decimation_keeps_extremes_in_order() {
        let points: Vec<PlotPoint> = (0..10_000).map(|i| PlotPoint::new(i as f64, if i == 5_000 { 99.0 } else { 0.0 })).collect();
        let out = decimate(&points, 200);
        assert!(out.len() <= 200);
        assert!(out.iter().any(|p| p.y == 99.0), "spike kept");
        assert!(out.windows(2).all(|w| w[0].x <= w[1].x), "in time order");
    }
}
