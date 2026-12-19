use pavodb::{Result, Value, json};
use std::time::{Duration, Instant};

pub const WARMUP: usize = 5;

fn distribution(values: &[u64]) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let percentile = |p: usize| sorted[(p * sorted.len()).div_ceil(100) - 1];
    json!({
        "raw":values, "p50":percentile(50), "p95":percentile(95),
        "p99":percentile(99), "max":percentile(100),
    })
}

#[derive(Default)]
pub struct Series {
    latency: Vec<u64>,
    first: Vec<u64>,
    failed: usize,
    warmup_failed: usize,
    warmup_ns: [Option<u64>; WARMUP],
    examples: Vec<Value>,
}

impl Series {
    pub fn record(&mut self, i: usize, elapsed: Duration, answer: Result<Option<Duration>>) {
        let warmup = i < WARMUP;
        match answer {
            Ok(first) if !warmup => {
                self.latency.push(elapsed.as_nanos() as u64);
                if let Some(first) = first {
                    self.first.push(first.as_nanos() as u64);
                }
            }
            Ok(_) => self.warmup_ns[i] = Some(elapsed.as_nanos() as u64),
            Err(error) => {
                if warmup {
                    self.warmup_failed += 1;
                } else {
                    self.failed += 1;
                }
                if self.examples.len() < 10 {
                    self.examples.push(json!({
                        "warmup":warmup, "index":i.saturating_sub(if warmup { 0 } else { WARMUP }),
                        "durationNs":elapsed.as_nanos() as u64, "stage":error.stage, "message":error.message,
                    }));
                }
            }
        }
    }

    pub fn report(&self) -> Value {
        json!({
            "attempted":self.latency.len()+self.failed, "successful":self.latency.len(),
            "failed":self.failed, "warmup":WARMUP, "warmupFailed":self.warmup_failed,
            "warmupNs":self.warmup_ns,
            "failureExamples":self.examples, "latencyNs":distribution(&self.latency),
            "firstRowNs":distribution(&self.first),
        })
    }
}

pub fn measure(
    samples: usize,
    mut request: impl FnMut(usize, Instant) -> Result<Option<Duration>>,
) -> Value {
    let mut series = Series::default();
    for i in 0..WARMUP + samples {
        let start = Instant::now();
        let result = request(i, start);
        series.record(i, start.elapsed(), result);
    }
    series.report()
}

pub fn summarize(measurements: Value) -> Value {
    let failed = measurements
        .as_object()
        .unwrap()
        .values()
        .map(|s| s["failed"].as_u64().unwrap() + s["warmupFailed"].as_u64().unwrap())
        .sum::<u64>();
    json!({"failed":failed, "measurements":measurements})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_and_denominators_survive_failures() {
        let data = (1..=100).rev().collect::<Vec<_>>();
        let d = distribution(&data);
        assert_eq!(d["p50"], 50);
        assert_eq!(d["p95"], 95);
        assert_eq!(d["p99"], 99);
        assert_eq!(d["max"], 100);
        let failed = measure(3, |_, _| Err(pavodb::Error::new("budget", "example")));
        assert_eq!(failed["attempted"], 3);
        assert_eq!(failed["failed"], 3);
        assert_eq!(failed["successful"], 0);
        assert_eq!(failed["warmupFailed"], WARMUP);
        assert_eq!(failed["warmupNs"], json!([null, null, null, null, null]));
        assert!(failed["latencyNs"].is_null());
        let mixed = measure(4, |i, t| {
            if i == WARMUP {
                Err(pavodb::Error::new("budget", "example"))
            } else {
                Ok(Some(t.elapsed()))
            }
        });
        assert_eq!(mixed["failed"], 1);
        assert_eq!(mixed["successful"], 3);
        assert_eq!(mixed["firstRowNs"]["raw"].as_array().unwrap().len(), 3);
        assert_eq!(
            summarize(json!({"mixed":mixed, "failed":failed}))["failed"],
            WARMUP + 4
        );
    }
}
