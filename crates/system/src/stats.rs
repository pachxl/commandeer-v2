//! CPU / RAM / GPU utilisation for the System Stats panel.
//!
//! CPU comes from `GetSystemTimes` deltas between samples, RAM from
//! `GlobalMemoryStatusEx`, GPU from the PDH "GPU Engine" counters Task Manager
//! reads (busiest engine across all processes), falling back to `nvidia-smi`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use commandeer_core::config::panel_ids;
use commandeer_core::{Ctx, Icon, Panel, PanelData, PanelRow, Tone};
use windows::core::w;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

/// Panel refresh interval.
pub const INTERVAL: Duration = Duration::from_secs(2);
/// A previous sample older than this is discarded (the palette was hidden),
/// and a short fresh window is measured instead.
const STALE_AFTER: Duration = Duration::from_secs(10);
/// Length of the priming window when there is no usable previous sample.
const PRIME_WINDOW: Duration = Duration::from_millis(250);

/// Cumulative CPU times (100 ns units). `kernel` includes idle time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

impl CpuTimes {
    pub fn now() -> Option<CpuTimes> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        Some(CpuTimes {
            idle: ft(idle),
            kernel: ft(kernel),
            user: ft(user),
        })
    }
}

/// Busy percentage between two samples; `None` if no time elapsed or the
/// counters went backwards.
pub fn cpu_percent(prev: CpuTimes, cur: CpuTimes) -> Option<f32> {
    let total_prev = prev.kernel.checked_add(prev.user)?;
    let total_cur = cur.kernel.checked_add(cur.user)?;
    let total = total_cur.checked_sub(total_prev)?;
    if total == 0 {
        return None;
    }
    let idle = cur.idle.saturating_sub(prev.idle).min(total);
    Some((((total - idle) as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

/// (used, total) physical memory in bytes.
pub fn memory() -> Option<(u64, u64)> {
    let mut s = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut s) }.ok()?;
    (s.ullTotalPhys > 0).then(|| (s.ullTotalPhys.saturating_sub(s.ullAvailPhys), s.ullTotalPhys))
}

/// The engine part of a "GPU Engine" instance name, without the process:
/// `pid_1234_luid_0x0_0xC2A5_phys_0_eng_0_engtype_3D` → `luid_0x0_0xC2A5_phys_0_eng_0_engtype_3D`.
pub fn gpu_engine_key(instance: &str) -> &str {
    instance.find("luid_").map(|i| &instance[i..]).unwrap_or(instance)
}

/// Task-Manager style GPU %: per-process utilisation summed per engine, then
/// the busiest engine. `None` when there are no instances.
pub fn gpu_utilization<'a>(items: impl IntoIterator<Item = (&'a str, f64)>) -> Option<f32> {
    let mut per_engine: HashMap<&str, f64> = HashMap::new();
    for (name, v) in items {
        if v.is_finite() {
            *per_engine.entry(gpu_engine_key(name)).or_default() += v.max(0.0);
        }
    }
    per_engine
        .values()
        .copied()
        .fold(None, |acc: Option<f64>, v| Some(acc.map_or(v, |a| a.max(v))))
        .map(|v| v.clamp(0.0, 100.0) as f32)
}

/// Busiest GPU from `nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits`.
pub fn parse_nvidia_smi(stdout: &str) -> Option<f32> {
    stdout
        .lines()
        .filter_map(|l| l.trim().parse::<f32>().ok())
        .fold(None, |acc: Option<f32>, v| Some(acc.map_or(v, |a| a.max(v))))
        .map(|v| v.clamp(0.0, 100.0))
}

fn nvidia_smi() -> Option<f32> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=utilization.gpu", "--format=csv,noheader,nounits"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_nvidia_smi(&String::from_utf8_lossy(&out.stdout))
}

/// An open PDH query on `\GPU Engine(*)\Utilization Percentage`.
struct PdhGpu {
    query: isize,
    counter: isize,
}

// PDH handles are plain process-wide handles; PDH is thread-safe.
unsafe impl Send for PdhGpu {}

impl PdhGpu {
    fn open() -> Option<PdhGpu> {
        unsafe {
            let mut query = 0isize;
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let mut q = PdhGpu { query, counter: 0 };
            if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut q.counter) != 0 {
                return None; // drop closes the query
            }
            q.collect().then_some(q)
        }
    }

    fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    /// Collect and compute. Needs a previous [`collect`](Self::collect).
    fn read(&self) -> Option<f32> {
        if !self.collect() {
            return None;
        }
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            let r = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return None;
            }
            // u64-aligned buffer: the items contain f64s.
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return None;
            }
            let slice = std::slice::from_raw_parts(items, count as usize);
            let names: Vec<(String, f64)> = slice
                .iter()
                // PDH_CSTATUS_VALID_DATA (0) / PDH_CSTATUS_NEW_DATA (1)
                .filter(|it| it.FmtValue.CStatus <= 1)
                .map(|it| {
                    (
                        it.szName.to_string().unwrap_or_default(),
                        it.FmtValue.Anonymous.doubleValue,
                    )
                })
                .collect();
            gpu_utilization(names.iter().map(|(n, v)| (n.as_str(), *v)))
        }
    }
}

impl Drop for PdhGpu {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

enum GpuSource {
    Unprobed,
    Pdh { q: PdhGpu, misses: u32 },
    NvidiaSmi,
    Unavailable,
}

/// One stats reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// 0..=100; `None` if CPU times are unavailable.
    pub cpu: Option<f32>,
    pub mem_used: u64,
    pub mem_total: u64,
    /// 0..=100; `None` when no GPU source works.
    pub gpu: Option<f32>,
}

/// Keeps the previous CPU sample and the open GPU query between readings.
pub struct StatsSampler {
    prev_cpu: Option<(CpuTimes, Instant)>,
    gpu: GpuSource,
}

impl Default for StatsSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl StatsSampler {
    pub fn new() -> Self {
        StatsSampler {
            prev_cpu: None,
            gpu: GpuSource::Unprobed,
        }
    }

    /// Take a reading. The first call (or one after a long pause) measures a
    /// short ~250 ms window so it can return real CPU/GPU numbers at once.
    pub fn sample(&mut self) -> Stats {
        let fresh = matches!(self.prev_cpu, Some((_, t)) if t.elapsed() < STALE_AFTER);
        if matches!(self.gpu, GpuSource::Unprobed) {
            self.gpu = match PdhGpu::open() {
                Some(q) => GpuSource::Pdh { q, misses: 0 },
                None => Self::probe_smi(),
            };
        } else if !fresh {
            if let GpuSource::Pdh { q, .. } = &self.gpu {
                q.collect();
            }
        }
        if !fresh {
            self.prev_cpu = CpuTimes::now().map(|t| (t, Instant::now()));
            std::thread::sleep(PRIME_WINDOW);
        }

        let cur = CpuTimes::now();
        let cpu = match (self.prev_cpu, cur) {
            (Some((p, _)), Some(c)) => cpu_percent(p, c),
            _ => None,
        };
        self.prev_cpu = cur.map(|t| (t, Instant::now()));

        let (mem_used, mem_total) = memory().unwrap_or((0, 0));
        Stats {
            cpu,
            mem_used,
            mem_total,
            gpu: self.gpu(),
        }
    }

    fn probe_smi() -> GpuSource {
        if nvidia_smi().is_some() {
            GpuSource::NvidiaSmi
        } else {
            GpuSource::Unavailable
        }
    }

    fn gpu(&mut self) -> Option<f32> {
        let (value, give_up) = match &mut self.gpu {
            GpuSource::Pdh { q, misses } => {
                let v = q.read();
                *misses = if v.is_some() { 0 } else { *misses + 1 };
                // Counters exist but never produce data: try nvidia-smi.
                (v, *misses >= 3)
            }
            GpuSource::NvidiaSmi => (nvidia_smi(), false),
            GpuSource::Unprobed | GpuSource::Unavailable => (None, false),
        };
        if give_up {
            self.gpu = Self::probe_smi();
        }
        value
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn pct(v: f32) -> String {
    format!("{}%", v.round().clamp(0.0, 100.0) as u32)
}

/// Panel rows: CPU, RAM, and GPU when available.
pub fn rows(s: &Stats) -> Vec<PanelRow> {
    let mut rows = vec![PanelRow {
        label: "CPU".into(),
        value: s.cpu.map(pct).unwrap_or_else(|| "—".into()),
        fraction: s.cpu.map(|c| (c / 100.0).clamp(0.0, 1.0)),
        hint: None,
        tone: s.cpu.map_or(Tone::Normal, |c| Tone::for_usage(c / 100.0)),
    }];
    if s.mem_total > 0 {
        let p = (s.mem_used as f64 / s.mem_total as f64 * 100.0) as f32;
        rows.push(PanelRow {
            label: "RAM".into(),
            value: format!("{}/{} GB · {}", gb(s.mem_used), gb(s.mem_total), pct(p)),
            fraction: Some((p / 100.0).clamp(0.0, 1.0)),
            hint: None,
            tone: Tone::for_usage(p / 100.0),
        });
    } else {
        rows.push(PanelRow {
            label: "RAM".into(),
            value: "—".into(),
            ..Default::default()
        });
    }
    if let Some(g) = s.gpu {
        rows.push(PanelRow {
            label: "GPU".into(),
            value: pct(g),
            fraction: Some((g / 100.0).clamp(0.0, 1.0)),
            hint: None,
            tone: Tone::for_usage(g / 100.0),
        });
    }
    rows
}

/// The System Stats panel.
pub struct SystemStatsPanel {
    sampler: Mutex<StatsSampler>,
}

impl SystemStatsPanel {
    pub fn new() -> Self {
        SystemStatsPanel {
            sampler: Mutex::new(StatsSampler::new()),
        }
    }
}

impl Default for SystemStatsPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel for SystemStatsPanel {
    fn id(&self) -> &str {
        panel_ids::SYSTEM_STATS
    }
    fn interval(&self) -> Duration {
        INTERVAL
    }
    fn refresh(&self, _ctx: &Ctx) -> PanelData {
        let stats = self.sampler.lock().unwrap_or_else(|e| e.into_inner()).sample();
        PanelData {
            title: "System".into(),
            icon: Icon::named("cpu"),
            rows: rows(&stats),
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(idle: u64, kernel: u64, user: u64) -> CpuTimes {
        CpuTimes { idle, kernel, user }
    }

    #[test]
    fn cpu_delta_math() {
        // 100 ticks elapsed (kernel 60 incl. idle 50, user 40) → 50% busy.
        assert_eq!(cpu_percent(t(0, 0, 0), t(50, 60, 40)), Some(50.0));
        // Fully idle.
        assert_eq!(cpu_percent(t(10, 10, 0), t(110, 110, 0)), Some(0.0));
        // Fully busy.
        assert_eq!(cpu_percent(t(10, 10, 0), t(10, 60, 50)), Some(100.0));
        // No time elapsed / counters reset.
        assert_eq!(cpu_percent(t(1, 2, 3), t(1, 2, 3)), None);
        assert_eq!(cpu_percent(t(1, 200, 3), t(1, 2, 3)), None);
        // Idle delta larger than total (clock skew) clamps to 0%.
        assert_eq!(cpu_percent(t(0, 0, 0), t(500, 50, 50)), Some(0.0));
    }

    #[test]
    fn gpu_engine_grouping() {
        assert_eq!(
            gpu_engine_key("pid_12_luid_0x0_0xC2A5_phys_0_eng_0_engtype_3D"),
            "luid_0x0_0xC2A5_phys_0_eng_0_engtype_3D"
        );
        assert_eq!(gpu_engine_key("weird"), "weird");
        let items = [
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 20.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 15.0),
            ("pid_1_luid_0x0_0x1_phys_0_eng_3_engtype_VideoDecode", 30.0),
            ("pid_3_luid_0x0_0x2_phys_0_eng_0_engtype_3D", 5.0),
        ];
        assert_eq!(gpu_utilization(items), Some(35.0));
        assert_eq!(gpu_utilization([("a", 80.0), ("pid_9_a", 70.0)]), Some(80.0));
        assert_eq!(gpu_utilization([("luid_x", 90.0), ("pid_1_luid_x", 40.0)]), Some(100.0));
        assert_eq!(gpu_utilization(std::iter::empty()), None);
        assert_eq!(gpu_utilization([("luid_x", f64::NAN)]), None);
    }

    #[test]
    fn nvidia_smi_parsing() {
        assert_eq!(parse_nvidia_smi("12\n"), Some(12.0));
        assert_eq!(parse_nvidia_smi("3\r\n 47 \r\n"), Some(47.0));
        assert_eq!(parse_nvidia_smi("[N/A]\n"), None);
        assert_eq!(parse_nvidia_smi(""), None);
    }

    #[test]
    fn panel_rows() {
        let gib = 1024 * 1024 * 1024u64;
        let r = rows(&Stats {
            cpu: Some(37.4),
            mem_used: 8 * gib,
            mem_total: 32 * gib,
            gpu: None,
        });
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].value, "37%");
        assert!((r[0].fraction.unwrap() - 0.374).abs() < 1e-6);
        assert_eq!(r[1].label, "RAM");
        assert_eq!(r[1].value, "8.0/32.0 GB · 25%");
        assert_eq!(r[1].fraction, Some(0.25));

        let r = rows(&Stats {
            cpu: None,
            mem_used: 0,
            mem_total: 0,
            gpu: Some(99.6),
        });
        assert_eq!(r.len(), 3);
        assert_eq!(r[0].value, "—");
        assert_eq!(r[0].fraction, None);
        assert_eq!(r[1].fraction, None);
        assert_eq!(r[2].label, "GPU");
        assert_eq!(r[2].value, "100%");
    }

    #[test]
    fn live_sample() {
        let mut s = StatsSampler::new();
        let a = s.sample();
        let cpu = a.cpu.expect("cpu primed on first sample");
        assert!((0.0..=100.0).contains(&cpu));
        assert!(a.mem_total > 0 && a.mem_used <= a.mem_total);
        if let Some(g) = a.gpu {
            assert!((0.0..=100.0).contains(&g));
        }
    }
}
