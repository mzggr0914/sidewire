use anyhow::Result;
use crossterm::{
    cursor::{MoveToColumn, MoveUp},
    queue,
    terminal::{Clear, ClearType, size},
};
use std::{
    io::{self, IsTerminal, Write},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) const INTERVAL: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Stats {
    label: String,
    total: Option<u64>,
    files: usize,
    active: usize,
    completed: usize,
    bytes: u64,
    speed: f64,
    started: Option<Instant>,
    finished: Option<Instant>,
    sample: Option<(Instant, u64)>,
}

fn amount(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} PiB")
}

fn fit(text: &str, width: usize) -> String {
    let mut remaining = width;
    text.chars()
        .filter(|ch| !ch.is_control())
        .take_while(|ch| {
            let Some(rest) = remaining.checked_sub(ch.width().unwrap_or(0)) else {
                return false;
            };
            remaining = rest;
            true
        })
        .collect()
}

impl Stats {
    fn line(&mut self, now: Instant, width: usize) -> String {
        if let Some((then, previous)) = self.sample {
            let elapsed = now.duration_since(then).as_secs_f64();
            if elapsed >= 0.05 {
                let current = self.bytes.saturating_sub(previous) as f64 / elapsed;
                self.speed = if self.speed == 0.0 {
                    current
                } else {
                    self.speed * 0.7 + current * 0.3
                };
                self.sample = Some((now, self.bytes));
            }
        }
        if self.started.is_none() && self.files == 0 {
            return fit(&format!("{}  Scanning...", self.label), width);
        }
        let done = self.completed == self.files;
        let mut info = amount(self.bytes);
        let mut percent = None;
        if let Some(total) = self.total {
            let pct = if done {
                100
            } else if total == 0 {
                0
            } else {
                (100u128 * self.bytes as u128 / total as u128).min(99) as usize
            };
            percent = Some(pct);
            info = format!("{pct:3}%  {info}/{}", amount(total));
        }
        if self.files > 1 {
            info.push_str(&format!(
                "  {}/{} files ({} active)",
                self.completed, self.files, self.active
            ));
        }
        if done {
            info.push_str("  Done");
            if let (Some(start), Some(end)) = (self.started, self.finished) {
                let elapsed = end.duration_since(start).as_secs_f64();
                if elapsed >= 0.1 {
                    info.push_str(&format!(
                        "  {elapsed:.1}s  {}/s",
                        amount((self.bytes as f64 / elapsed) as u64)
                    ));
                }
            }
        } else if self.speed >= 1.0 {
            info.push_str(&format!("  {}/s", amount(self.speed as u64)));
            if let Some(total) = self.total {
                let seconds = (total.saturating_sub(self.bytes) as f64 / self.speed).ceil() as u64;
                info.push_str(&format!("  ETA {:02}:{:02}", seconds / 60, seconds % 60));
            }
        }
        let room = width.saturating_sub(info.width() + 2);
        let label = fit(&self.label, room.clamp(6, 34).min(width / 3));
        let bar_width = room.saturating_sub(label.width() + 4).min(24);
        let bar = if let Some(pct) = percent
            && bar_width >= 6
        {
            let filled = pct * bar_width / 100;
            format!(
                "[{}{}]  ",
                "#".repeat(filled),
                "-".repeat(bar_width - filled)
            )
        } else {
            String::new()
        };
        fit(&format!("{label}  {bar}{info}"), width)
    }
}

#[derive(Clone, Default)]
pub(super) struct Meter(Option<Arc<Mutex<Stats>>>);

impl Meter {
    pub(super) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn plan(&self, files: usize, total: Option<u64>) {
        if let Some(stats) = &self.0 {
            let mut stats = stats.lock().unwrap();
            stats.files = files;
            stats.total = total;
            let now = Instant::now();
            stats.sample = Some((now, 0));
            stats.started = Some(now);
        }
    }

    pub(super) fn start(&self) -> FileMeter {
        if let Some(stats) = &self.0 {
            stats.lock().unwrap().active += 1;
        }
        FileMeter {
            batch: self.clone(),
            reported: 0,
        }
    }
}

// Each worker receives absolute counters. Only its delta goes into the batch.
pub(super) struct FileMeter {
    batch: Meter,
    reported: u64,
}

impl FileMeter {
    pub(super) fn update(&mut self, bytes: u64, total: u64) {
        if let Some(stats) = &self.batch.0 {
            let mut stats = stats.lock().unwrap();
            if stats.files == 1 {
                stats.total = Some(total);
            }
            stats.bytes += bytes.saturating_sub(self.reported);
            self.reported = self.reported.max(bytes);
        }
    }

    pub(super) fn finish(mut self, bytes: u64) {
        self.update(bytes, bytes);
        if let Some(stats) = &self.batch.0 {
            let mut stats = stats.lock().unwrap();
            stats.completed += 1;
            if stats.completed == stats.files {
                stats.finished = Some(Instant::now());
            }
        }
    }
}

impl Drop for FileMeter {
    fn drop(&mut self) {
        if let Some(stats) = &self.batch.0 {
            stats.lock().unwrap().active -= 1;
        }
    }
}

pub(super) struct Display {
    enabled: bool,
    rows: Vec<Arc<Mutex<Stats>>>,
    drawn: usize,
}

impl Display {
    pub(super) fn new(disabled: bool) -> Self {
        Self {
            enabled: !disabled && io::stderr().is_terminal() && io::stdout().is_terminal(),
            rows: Vec::new(),
            drawn: 0,
        }
    }

    pub(super) fn meter(&mut self, label: String) -> Meter {
        if !self.enabled {
            return Meter::default();
        }
        let row = Arc::new(Mutex::new(Stats {
            label,
            ..Stats::default()
        }));
        self.rows.push(row.clone());
        Meter(Some(row))
    }

    fn render(&mut self, last: bool) -> io::Result<()> {
        let (width, height) = size().unwrap_or((80, 24));
        let now = Instant::now();
        let mut out = io::stderr().lock();
        if self.drawn > 0 {
            queue!(out, MoveToColumn(0))?;
            if self.drawn > 1 {
                queue!(out, MoveUp((self.drawn - 1) as u16))?;
            }
            queue!(out, Clear(ClearType::FromCursorDown))?;
        }
        let rows = self.rows.len().min(usize::from(height.saturating_sub(1)));
        for (i, row) in self.rows.iter().take(rows).enumerate() {
            if i != 0 {
                writeln!(out)?;
            }
            let text = row
                .lock()
                .unwrap()
                .line(now, usize::from(width.saturating_sub(1)));
            write!(out, "{text}")?;
        }
        if last {
            writeln!(out)?;
        }
        self.drawn = rows;
        out.flush()
    }

    pub(super) async fn run<T>(mut self, operation: impl Future<Output = Result<T>>) -> Result<T> {
        if !self.enabled {
            return operation.await;
        }
        tokio::pin!(operation);
        let mut timer =
            tokio::time::interval_at(tokio::time::Instant::now() + INTERVAL * 2, INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = loop {
            tokio::select! {
                result = &mut operation => break result,
                signal = tokio::signal::ctrl_c() => {
                    signal?;
                    break Err(anyhow::anyhow!("transfer canceled"));
                }
                _ = timer.tick(), if self.enabled => {
                    if self.render(false).is_err() { self.enabled = false; }
                }
            }
        };
        if self.drawn > 0 {
            if result.is_ok() {
                let _ = self.render(true);
            } else {
                eprintln!();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_absolute_counters_are_not_double_counted() {
        let stats = Arc::new(Mutex::new(Stats::default()));
        let batch = Meter(Some(stats.clone()));
        batch.plan(2, Some(1000));
        let mut a = batch.start();
        let mut b = batch.start();
        a.update(500, 800);
        b.update(200, 200);
        a.update(500, 800);
        let draw = || stats.lock().unwrap().line(Instant::now(), 120);
        assert!(draw().contains("70%"));
        b.finish(200);
        a.update(800, 800);
        assert!(draw().contains("99%"));
        a.finish(800);
        assert!(draw().contains("100%"));
        assert_eq!(stats.lock().unwrap().bytes, 1000);
    }

    #[test]
    fn parallel_batches_keep_device_totals_and_zero_length_files_separate() {
        let sizes: Vec<u64> = (0..2048).map(|i| i % 19 * 1024).collect();
        let total = sizes.iter().sum::<u64>();
        let mut display = Display {
            enabled: true,
            rows: Vec::new(),
            drawn: 0,
        };
        let meters = [1, 4, 16].map(|jobs| {
            let meter = display.meter(format!("device-{jobs}"));
            meter.plan(sizes.len(), Some(total));
            (jobs, meter)
        });
        for (index, (jobs, meter)) in meters.iter().enumerate() {
            for group in sizes.chunks(*jobs) {
                let files: Vec<_> = group
                    .iter()
                    .map(|&size| {
                        let mut file = meter.start();
                        file.update(size / 2, size);
                        file.update(size / 2, size);
                        (file, size)
                    })
                    .collect();
                assert_eq!(display.rows[index].lock().unwrap().active, group.len());
                for (file, size) in files.into_iter().rev() {
                    file.finish(size);
                }
            }
            for (id, row) in display.rows.iter().enumerate() {
                let stats = row.lock().unwrap();
                assert_eq!(stats.bytes, if id <= index { total } else { 0 });
                assert_eq!(stats.completed, if id <= index { sizes.len() } else { 0 });
                assert_eq!(stats.active, 0);
            }
        }
    }

    #[test]
    fn unknown_and_zero_sizes_and_narrow_terminals() {
        let mut s = Stats {
            files: 2,
            label: "한글\x1b\r\nfile".into(),
            ..Stats::default()
        };
        let draw = s.line(Instant::now(), 20);
        assert!(!draw.contains('%') && !draw.chars().any(char::is_control));
        assert!(draw.width() <= 20);
        s.total = Some(0);
        assert!(s.line(Instant::now(), 80).contains(" 0%"));
        s.completed = 2;
        assert!(s.line(Instant::now(), 80).contains("100%"));
    }

    #[test]
    fn formats_live_rate_and_eta_without_waiting_for_another_chunk() {
        let start = Instant::now();
        let mut stats = Stats {
            label: "Pull 피아노 타일 2.apks".into(),
            total: Some(10 * 1024 * 1024),
            files: 1,
            bytes: 2 * 1024 * 1024,
            sample: Some((start, 0)),
            ..Stats::default()
        };
        let line = stats.line(start + Duration::from_secs(1), 110);
        assert!(
            line.contains("20%") && line.contains("2.0 MiB/s") && line.contains("ETA 00:04"),
            "{line}"
        );
        assert!(line.width() <= 110);
        assert!(!Display::new(true).meter("disabled".into()).enabled());
    }
}
