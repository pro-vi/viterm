use config::configuration;
use config::lua::get_or_create_sub_module;
use config::lua::mlua::Lua;
use hdrhistogram::Histogram;
use metrics::{Counter, Gauge, Key, KeyName, Metadata, Recorder, SharedString, Unit};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tabout::{tabulate_output, Alignment, Column};

static ENABLE_STAT_PRINT: AtomicBool = AtomicBool::new(true);

/// A timing row counts the values that took longer than each of these.
const SLOW_LIMITS: [Duration; 3] = [
    Duration::from_millis(30),
    Duration::from_millis(100),
    Duration::from_millis(250),
];

lazy_static::lazy_static! {
    static ref INNER: Arc<Mutex<Inner>> = make_inner();
}

struct ThroughputInner {
    hist: Histogram<u64>,
    last: Option<Instant>,
    count: u64,
}

struct Throughput {
    inner: Mutex<ThroughputInner>,
}

impl Throughput {
    fn new() -> Self {
        Self {
            inner: Mutex::new(ThroughputInner {
                hist: Histogram::new(2).expect("failed to create histogram"),
                last: None,
                count: 0,
            }),
        }
    }
    fn current(&self) -> u64 {
        self.inner.lock().current()
    }

    fn percentiles(&self) -> (u64, u64, u64) {
        let inner = self.inner.lock();
        let p50 = inner.hist.value_at_percentile(50.);
        let p75 = inner.hist.value_at_percentile(75.);
        let p95 = inner.hist.value_at_percentile(95.);
        (p50, p75, p95)
    }
}

impl ThroughputInner {
    fn add(&mut self, value: u64) {
        if let Some(ref last) = self.last {
            let elapsed = last.elapsed();
            if elapsed > Duration::from_secs(1) {
                self.hist.record(self.count).ok();
                self.count = 0;
                self.last = Some(Instant::now());
            }
        } else {
            // Start a new window
            self.last = Some(Instant::now());
        };
        self.count += value;
    }

    fn current(&mut self) -> u64 {
        if let Some(ref last) = self.last {
            let elapsed = last.elapsed();
            if elapsed > Duration::from_secs(1) {
                self.hist.record(self.count).ok();
                self.count = 0;
                self.last = Some(Instant::now());
            }
        }
        self.count
    }
}

impl metrics::HistogramFn for Throughput {
    fn record(&self, value: f64) {
        self.inner.lock().add(value as u64);
    }
}

/// The histogram keeps 2 significant digits and no sum, so the exact count
/// and sum of what it accepted are kept beside it, as are the counts over
/// `SLOW_LIMITS`, which mean nothing for a `.size` key.
struct Recorded {
    hist: Histogram<u64>,
    count: u64,
    sum: u128,
    slow: [u64; SLOW_LIMITS.len()],
}

struct ScaledHistogram {
    hist: Mutex<Recorded>,
    scale: f64,
}

impl ScaledHistogram {
    fn new(scale: f64) -> Arc<Self> {
        Arc::new(Self {
            hist: Mutex::new(Recorded {
                hist: Histogram::new(2).expect("failed to create new Histogram"),
                count: 0,
                sum: 0,
                slow: [0; SLOW_LIMITS.len()],
            }),
            scale,
        })
    }

    /// How many values were recorded, and their sum, in the scaled unit.
    fn totals(&self) -> (u64, u128) {
        let recorded = self.hist.lock();
        (recorded.count, recorded.sum)
    }

    fn percentiles(&self) -> (u64, u64, u64) {
        let hist = &self.hist.lock().hist;
        let p50 = hist.value_at_percentile(50.);
        let p75 = hist.value_at_percentile(75.);
        let p95 = hist.value_at_percentile(95.);
        (p50, p75, p95)
    }

    fn latency_percentiles(&self) -> (Duration, Duration, Duration) {
        let hist = &self.hist.lock().hist;
        let p50 = pctile_latency(hist, 50.);
        let p75 = pctile_latency(hist, 75.);
        let p95 = pctile_latency(hist, 95.);
        (p50, p75, p95)
    }

    /// The printed row, one cell for each of `histogram_columns`. Percentiles
    /// and total are bytes for a `.size` key, else durations; a `.size` key
    /// prints `-` for the slow counts.
    fn row(&self, key: &Key) -> Vec<String> {
        // Read under one lock, so that the counts and the sum cover the same
        // values.
        let (count, sum, slow) = {
            let recorded = self.hist.lock();
            (recorded.count, recorded.sum, recorded.slow)
        };
        if key.name().ends_with(".size") {
            let (p50, p75, p95) = self.percentiles();
            let mut row = vec![
                key.to_string(),
                p50.to_string(),
                p75.to_string(),
                p95.to_string(),
                count.to_string(),
                sum.to_string(),
            ];
            row.extend(SLOW_LIMITS.map(|_| "-".to_string()));
            row
        } else {
            let (p50, p75, p95) = self.latency_percentiles();
            let total = Duration::from_nanos(sum.min(u64::MAX as u128) as u64);
            let mut row = vec![
                key.to_string(),
                format!("{:.2?}", p50),
                format!("{:.2?}", p75),
                format!("{:.2?}", p95),
                count.to_string(),
                format!("{:.2?}", total),
            ];
            row.extend(slow.map(|over| over.to_string()));
            row
        }
    }
}

impl metrics::HistogramFn for ScaledHistogram {
    fn record(&self, value: f64) {
        let value = (value * self.scale) as u64;
        let mut recorded = self.hist.lock();
        if recorded.hist.record(value).is_ok() {
            recorded.count += 1;
            recorded.sum += value as u128;
            let value = Duration::from_nanos(value);
            for (over, limit) in recorded.slow.iter_mut().zip(SLOW_LIMITS) {
                *over += u64::from(value > limit);
            }
        }
    }
}

/// Each name is one word, as is each cell `row` prints after the key, so a
/// reader can match the two by splitting on whitespace.
fn histogram_columns() -> Vec<Column> {
    ["STAT", "p50", "p75", "p95", "count", "total"]
        .iter()
        .map(|name| name.to_string())
        .chain(SLOW_LIMITS.iter().map(|limit| format!(">{:?}", limit)))
        .map(|name| Column {
            name,
            alignment: Alignment::Left,
        })
        .collect()
}

fn pctile_latency(histogram: &Histogram<u64>, p: f64) -> Duration {
    Duration::from_nanos(histogram.value_at_percentile(p))
}

struct MyCounter {
    value: AtomicUsize,
}

impl metrics::CounterFn for MyCounter {
    fn increment(&self, value: u64) {
        self.value.fetch_add(value as usize, Ordering::Relaxed);
    }

    fn absolute(&self, value: u64) {
        self.value.store(value as usize, Ordering::Relaxed);
    }
}

struct Inner {
    histograms: HashMap<Key, Arc<ScaledHistogram>>,
    throughput: HashMap<Key, Arc<Throughput>>,
    counters: HashMap<Key, Arc<MyCounter>>,
}

impl Inner {
    fn run(inner: Arc<Mutex<Inner>>, role: &'static str) {
        let mut last_print = Instant::now();

        let rate_cols = vec![
            Column {
                name: "STAT".to_string(),
                alignment: Alignment::Left,
            },
            Column {
                name: "current".to_string(),
                alignment: Alignment::Left,
            },
            Column {
                name: "p50".to_string(),
                alignment: Alignment::Left,
            },
            Column {
                name: "p75".to_string(),
                alignment: Alignment::Left,
            },
            Column {
                name: "p95".to_string(),
                alignment: Alignment::Left,
            },
        ];
        let cols = histogram_columns();
        let count_cols = vec![
            Column {
                name: "STAT".to_string(),
                alignment: Alignment::Left,
            },
            Column {
                name: "COUNT".to_string(),
                alignment: Alignment::Left,
            },
        ];

        let started = Instant::now();
        let mut seq = 0u64;
        loop {
            std::thread::sleep(Duration::from_secs(1));

            if !ENABLE_STAT_PRINT.load(Ordering::Acquire) {
                break;
            }

            let seconds = configuration().periodic_stat_logging;
            if seconds == 0 {
                continue;
            }
            if last_print.elapsed() >= Duration::from_secs(seconds) {
                // Rows are copied under the lock and written after it is
                // released: every metric call takes this lock, and a slow
                // stderr must not hold them up.
                let (mut rates, mut histograms, mut counts) = (vec![], vec![], vec![]);
                {
                    let mut inner = inner.lock();
                    for (key, tput) in &mut inner.throughput {
                        let current = tput.current();
                        let (p50, p75, p95) = tput.percentiles();
                        rates.push(vec![
                            key.to_string(),
                            format!("{:.2?}", current),
                            format!("{:.2?}", p50),
                            format!("{:.2?}", p75),
                            format!("{:.2?}", p95),
                        ]);
                    }
                    for (key, histogram) in &inner.histograms {
                        histograms.push(histogram.row(key));
                    }
                    for (key, count) in &inner.counters {
                        counts.push(vec![
                            key.to_string(),
                            count.value.load(Ordering::Relaxed).to_string(),
                        ]);
                    }
                }
                seq += 1;
                let mut out = std::io::stderr().lock();
                let stamp = stamp_line(role, std::process::id(), started.elapsed(), seq);
                writeln!(out, "\n{}", stamp).ok();
                for (columns, data) in [
                    (&rate_cols, &mut rates),
                    (&cols, &mut histograms),
                    (&count_cols, &mut counts),
                ] {
                    data.sort_by(|a, b| a[0].cmp(&b[0]));
                    writeln!(out).ok();
                    tabulate_output(columns, data, &mut out).ok();
                }

                last_print = Instant::now();
            }
        }
    }
}

/// The line that opens each printed set of tables: which process printed it,
/// how long it had run, and the set's number, so a reader can tell processes
/// apart in one log and take differences between sets.
fn stamp_line(role: &str, pid: u32, uptime: Duration, seq: u64) -> String {
    format!(
        "STATS {} pid {} uptime {} seq {}",
        role,
        pid,
        uptime.as_secs(),
        seq
    )
}

fn make_inner() -> Arc<Mutex<Inner>> {
    Arc::new(Mutex::new(Inner {
        histograms: HashMap::new(),
        throughput: HashMap::new(),
        counters: HashMap::new(),
    }))
}

pub struct Stats {
    inner: Arc<Mutex<Inner>>,
}

impl Stats {
    pub fn new() -> Self {
        Self {
            inner: Arc::clone(&INNER),
        }
    }

    /// Installs the recorder and starts printing its tables every
    /// `periodic_stat_logging` seconds; `role` names the process in the line
    /// that opens each printed set.
    pub fn init(role: &'static str) -> anyhow::Result<()> {
        let stats = Self::new();
        let inner = Arc::clone(&stats.inner);
        std::thread::spawn(move || Inner::run(inner, role));
        metrics::set_global_recorder(stats)
            .map_err(|e| anyhow::anyhow!("Failed to set metrics recorder:{}", e))
    }
}

impl Recorder for Stats {
    fn describe_counter(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn describe_gauge(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn describe_histogram(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn register_counter(&self, key: &Key, _metadata: &Metadata) -> Counter {
        let mut inner = self.inner.lock();
        match inner.counters.get(key) {
            Some(existing) => Counter::from_arc(existing.clone()),
            None => {
                let counter = Arc::new(MyCounter {
                    value: AtomicUsize::new(0),
                });
                inner.counters.insert(key.clone(), counter.clone());
                metrics::Counter::from_arc(counter)
            }
        }
    }

    fn register_gauge(&self, _key: &Key, _metadata: &Metadata) -> Gauge {
        Gauge::noop()
    }

    fn register_histogram(&self, key: &Key, _metadata: &Metadata) -> metrics::Histogram {
        let mut inner = self.inner.lock();
        if key.name().ends_with(".rate") {
            match inner.throughput.get(key) {
                Some(existing) => metrics::Histogram::from_arc(existing.clone()),
                None => {
                    let tput = Arc::new(Throughput::new());
                    inner.throughput.insert(key.clone(), tput.clone());

                    metrics::Histogram::from_arc(tput)
                }
            }
        } else {
            match inner.histograms.get(key) {
                Some(existing) => metrics::Histogram::from_arc(existing.clone()),
                None => {
                    let scale = if key.name().ends_with(".size") {
                        1.0
                    } else {
                        // Assume seconds; convert to nanoseconds
                        1_000_000_000.0
                    };

                    let histogram = ScaledHistogram::new(scale);
                    inner.histograms.insert(key.clone(), histogram.clone());

                    metrics::Histogram::from_arc(histogram)
                }
            }
        }
    }
}

pub fn register(lua: &Lua) -> anyhow::Result<()> {
    let metrics_mod = get_or_create_sub_module(lua, "metrics")?;
    metrics_mod.set(
        "get_counters",
        lua.create_function(|_, _: ()| {
            let inner = INNER.lock();
            let counters: HashMap<String, usize> = inner
                .counters
                .iter()
                .map(|(k, v)| (k.name().to_string(), v.value.load(Ordering::Relaxed)))
                .collect();
            Ok(counters)
        })?,
    )?;
    metrics_mod.set(
        "get_throughput",
        lua.create_function(|_, _: ()| {
            let mut inner = INNER.lock();
            let counters: HashMap<String, HashMap<String, u64>> = inner
                .throughput
                .iter_mut()
                .map(|(k, tput)| {
                    let mut res = HashMap::new();
                    res.insert("current".to_string(), tput.current());
                    let (p50, p75, p95) = tput.percentiles();
                    res.insert("p50".to_string(), p50);
                    res.insert("p75".to_string(), p75);
                    res.insert("p95".to_string(), p95);
                    (k.name().to_string(), res)
                })
                .collect();
            Ok(counters)
        })?,
    )?;
    metrics_mod.set(
        "get_sizes",
        lua.create_function(|_, _: ()| {
            let mut inner = INNER.lock();
            let counters: HashMap<String, HashMap<String, u64>> = inner
                .histograms
                .iter_mut()
                .filter_map(|(key, hist)| {
                    if key.name().ends_with(".size") {
                        let mut res = HashMap::new();
                        let (p50, p75, p95) = hist.percentiles();
                        let (count, sum) = hist.totals();
                        res.insert("p50".to_string(), p50);
                        res.insert("p75".to_string(), p75);
                        res.insert("p95".to_string(), p95);
                        res.insert("count".to_string(), count);
                        res.insert("total".to_string(), sum.min(u64::MAX as u128) as u64);
                        Some((key.name().to_string(), res))
                    } else {
                        None
                    }
                })
                .collect();
            Ok(counters)
        })?,
    )?;
    metrics_mod.set(
        "get_latency",
        lua.create_function(|_, _: ()| {
            let mut inner = INNER.lock();
            let counters: HashMap<String, HashMap<String, String>> = inner
                .histograms
                .iter_mut()
                .filter_map(|(key, hist)| {
                    if !key.name().ends_with(".size") {
                        let mut res = HashMap::new();
                        let (p50, p75, p95) = hist.latency_percentiles();
                        let (count, sum) = hist.totals();
                        let total = Duration::from_nanos(sum.min(u64::MAX as u128) as u64);
                        res.insert("p50".to_string(), format!("{p50:?}"));
                        res.insert("p75".to_string(), format!("{p75:?}"));
                        res.insert("p95".to_string(), format!("{p95:?}"));
                        res.insert("count".to_string(), count.to_string());
                        res.insert("total".to_string(), format!("{total:?}"));
                        Some((key.name().to_string(), res))
                    } else {
                        None
                    }
                })
                .collect();
            Ok(counters)
        })?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics::HistogramFn;
    use tabout::tabulate_output_as_string;

    #[test]
    fn slow_counts_take_only_values_over_a_limit() {
        let slow_counts = |durations: [Duration; 3]| {
            let hist = ScaledHistogram::new(1_000_000_000.0);
            for duration in durations {
                hist.record(duration.as_secs_f64());
            }
            let recorded = hist.hist.lock();
            recorded.slow
        };
        // Closer to each limit than the histogram's 2 significant digits.
        let past = SLOW_LIMITS.map(|limit| limit + Duration::from_nanos(1));
        assert_eq!(slow_counts(SLOW_LIMITS), [2, 1, 0]);
        assert_eq!(slow_counts(past), [3, 2, 1]);
        assert_eq!(slow_counts([Duration::from_secs(4); 3]), [3, 3, 3]);
    }

    #[test]
    fn every_histogram_row_has_one_word_per_column() {
        let timing = ScaledHistogram::new(1_000_000_000.0);
        timing.record(0.150);
        let size = ScaledHistogram::new(1.0);
        size.record(200_000_000.0);
        let table = tabulate_output_as_string(
            &histogram_columns(),
            &[
                timing.row(&Key::from_name("rpc")),
                size.row(&Key::from_name("pdu.size")),
            ],
        )
        .unwrap();
        let words: Vec<Vec<&str>> = table
            .lines()
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert_eq!(
            words[0],
            ["STAT", "p50", "p75", "p95", "count", "total", ">30ms", ">100ms", ">250ms"]
        );
        assert_eq!(words[1][4..], ["1", "150.00ms", "1", "1", "0"]);
        assert_eq!(words[2][4..], ["1", "200000000", "-", "-", "-"]);
    }

    #[test]
    fn latency_row_has_exact_count_and_total() {
        let hist = ScaledHistogram::new(1_000_000_000.0);
        for seconds in [0.001234567, 0.002345678, 0.003456789] {
            hist.record(seconds);
        }
        assert_eq!(hist.totals(), (3, 1_234_567 + 2_345_678 + 3_456_789));
        let row = hist.row(&Key::from_name("gui.paint.impl"));
        assert_eq!(row[0], "Key(gui.paint.impl)");
        assert_eq!(row[4], "3");
        assert_eq!(row[5], "7.04ms");
    }

    #[test]
    fn size_row_prints_integers() {
        let hist = ScaledHistogram::new(1.0);
        hist.record(10.0);
        hist.record(20.0);
        let row = hist.row(&Key::from_name("pdu.encode.size"));
        assert_eq!(row[1..], ["10", "20", "20", "2", "30", "-", "-", "-"]);
    }

    #[test]
    fn empty_histogram_row_is_zero() {
        let hist = ScaledHistogram::new(1_000_000_000.0);
        let row = hist.row(&Key::from_name("gui.tabbar.rebuild"));
        assert_eq!(row[4..], ["0", "0.00ns", "0", "0", "0"]);
    }

    #[test]
    fn stamp_line_names_the_process_and_the_set() {
        assert_eq!(
            stamp_line("gui", 42, Duration::from_millis(61_500), 2),
            "STATS gui pid 42 uptime 61 seq 2"
        );
    }
}
