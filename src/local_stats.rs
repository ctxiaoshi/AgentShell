use crate::remote::Stats;
use std::time::{Duration, Instant};
use sysinfo::{DiskRefreshKind, Disks, Networks, System};
use tokio::sync::watch;

// One sampler per application, independent of PTYs and their lifetimes.
pub fn monitor() -> Option<watch::Receiver<Option<Stats>>> {
    let (send, recv) = watch::channel(None);
    std::thread::Builder::new()
        .name("local-stats".into())
        .spawn(move || {
            let mut system = System::new();
            let storage = DiskRefreshKind::nothing().with_storage();
            let mut disks = Disks::new_with_refreshed_list_specifics(storage);
            #[cfg(windows)]
            let root = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\";
            #[cfg(not(windows))]
            let root = "/";
            let mut disk = disks.list_mut().iter_mut().find(|disk| {
                disk.mount_point()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&root)
            });
            #[cfg(windows)]
            let gpu = windows_gpu::Counter::open();
            let mut networks = Networks::new_with_refreshed_list();
            system.refresh_cpu_usage();
            let mut last = Instant::now();
            while !send.is_closed() {
                std::thread::sleep(Duration::from_secs(1));
                system.refresh_cpu_usage();
                system.refresh_memory();
                networks.refresh(true);
                let now = Instant::now();
                let elapsed = now.duration_since(last).as_secs_f64();
                last = now;
                let (mut rx, mut tx) = (0u64, 0u64);
                for (name, data) in &networks {
                    if name == "lo"
                        || name == "lo0"
                        || name.starts_with("Loopback Pseudo-Interface")
                    {
                        continue;
                    }
                    rx = rx.saturating_add(data.received());
                    tx = tx.saturating_add(data.transmitted());
                }
                let disk = disk.as_mut().and_then(|d| {
                    if !d.refresh_specifics(storage) || d.total_space() == 0 {
                        return None;
                    }
                    Some(
                        100. * d.total_space().saturating_sub(d.available_space()) as f32
                            / d.total_space() as f32,
                    )
                });
                let stats = Stats {
                    cpu: system.global_cpu_usage().clamp(0., 100.),
                    ram: 100. * system.used_memory() as f32 / system.total_memory().max(1) as f32,
                    disk,
                    rx: (rx as f64 / elapsed) as u64,
                    tx: (tx as f64 / elapsed) as u64,
                    #[cfg(windows)]
                    gpu: gpu.as_ref().and_then(windows_gpu::Counter::read),
                    #[cfg(target_os = "linux")]
                    gpu: linux_gpu(),
                    #[cfg(not(any(windows, target_os = "linux")))]
                    gpu: None,
                };
                if send.send(Some(stats)).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(recv)
}

#[cfg(target_os = "linux")]
fn linux_gpu() -> Option<f32> {
    std::fs::read_dir("/sys/class/drm")
        .ok()?
        .flatten()
        .filter_map(|entry| {
            std::fs::read_to_string(entry.path().join("device/gpu_busy_percent")).ok()
        })
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .filter(|n| (0. ..=100.).contains(n))
        .reduce(f32::max)
}

#[cfg(windows)]
mod windows_gpu {
    use std::{
        collections::HashMap,
        ptr::{null, null_mut},
    };
    use windows_sys::{
        Win32::{Globalization::lstrlenW, System::Performance::*},
        core::w,
    };

    pub struct Counter {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }
    impl Drop for Counter {
        fn drop(&mut self) {
            // SAFETY: open constructs Self only after PdhOpenQueryW succeeds.
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
    impl Counter {
        pub fn open() -> Option<Self> {
            let mut query = null_mut();
            // SAFETY: PDH owns the handles until the query is closed. All
            // calls happen on the sampler thread with valid output pointers.
            unsafe {
                if PdhOpenQueryW(null(), 0, &mut query) != 0 {
                    return None;
                }
                let mut gpu = Self {
                    query,
                    counter: null_mut(),
                };
                let path = w!(r"\GPU Engine(*)\Utilization Percentage");
                if PdhAddEnglishCounterW(query, path, 0, &mut gpu.counter) != 0 {
                    return None;
                }
                PdhCollectQueryData(query);
                Some(gpu)
            }
        }
        pub fn read(&self) -> Option<f32> {
            let (mut bytes, mut count) = (0, 0);
            // SAFETY: use PDH's required byte length and item alignment. On
            // success PDH stores both the records and their UTF-16 names in
            // the live buffer. PDH_FMT_DOUBLE selects the doubleValue member.
            unsafe {
                if PdhCollectQueryData(self.query) != 0
                    || PdhGetFormattedCounterArrayW(
                        self.counter,
                        PDH_FMT_DOUBLE,
                        &mut bytes,
                        &mut count,
                        null_mut(),
                    ) != PDH_MORE_DATA
                    || bytes == 0
                    || bytes > 16 << 20
                {
                    return None;
                }
                let slots = (bytes as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
                let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); slots];
                if PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut bytes,
                    &mut count,
                    items.as_mut_ptr(),
                ) != 0
                {
                    return None;
                }
                let mut engines = HashMap::<String, f64>::new();
                for item in items.get(..count as usize)? {
                    if item.szName.is_null()
                        || !matches!(
                            item.FmtValue.CStatus,
                            PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                        )
                    {
                        continue;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(
                        item.szName,
                        lstrlenW(item.szName) as usize,
                    ));
                    // Per-process counters share the same adapter and engine
                    // suffix. Sum each engine, then show the busiest one.
                    let Some((_, engine)) = name.split_once("_luid_") else {
                        continue;
                    };
                    *engines.entry(engine.to_owned()).or_default() +=
                        item.FmtValue.Anonymous.doubleValue;
                }
                engines
                    .into_values()
                    .reduce(f64::max)
                    .map(|n| n.clamp(0., 100.) as f32)
            }
        }
    }
}
