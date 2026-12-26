//! Health values of the device.
use serde_json::{json, Map, Value};
use std::ffi::CString;
use std::net::UdpSocket;
use std::path::Path;

/// Busy and total time since the start, from `/proc/stat`.
fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let fields = stat.lines().next()?.strip_prefix("cpu ")?;
    let times: Vec<u64> = fields.split_whitespace().take(8).filter_map(|t| t.parse().ok()).collect();
    let total: u64 = times.iter().sum();
    Some((total - times.get(3)? - times.get(4)?, total))
}

fn memory_percent(meminfo: &str) -> Option<f64> {
    let field = |name: &str| -> Option<f64> {
        let line = meminfo.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?;
        line.split_whitespace().next()?.parse().ok()
    };
    let total = field("MemTotal")?;
    Some(tenths((total - field("MemAvailable")?) / total * 100.0))
}

fn root_is_protected(mounts: &str) -> bool {
    // The last entry is the one in effect.
    let root = mounts.lines().rfind(|l| l.split(' ').nth(1) == Some("/"));
    let mut fields = root.unwrap_or("").split(' ').skip(2);
    fields.next() == Some("overlay") || fields.next().is_some_and(|options| options.split(',').any(|o| o == "ro"))
}

fn tenths(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn temperature() -> Option<f64> {
    let sensors: Vec<_> = std::fs::read_dir("/sys/class/hwmon").ok()?.flatten().map(|e| e.path()).collect();
    let value = ["coretemp", "k10temp", "acpitz"].iter().find_map(|name| {
        let sensor = sensors.iter().find(|s| read(s.join("name")).trim() == *name)?;
        read(sensor.join("temp1_input")).trim().parse::<f64>().ok()
    })?;
    Some(tenths(value / 1000.0))
}

fn disk_percent(path: &Path) -> Option<f64> {
    let path = CString::new(path.to_str()?).ok()?;
    let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut info) } != 0 {
        return None;
    }
    let used = (info.f_blocks - info.f_bfree) as f64;
    Some(tenths(used / (used + info.f_bavail as f64) * 100.0))
}

/// The address of the interface that leads out. Nothing is sent.
fn address() -> String {
    let route = |local, target| {
        let socket = UdpSocket::bind((local, 0)).ok()?;
        socket.connect((target, 80)).ok()?;
        Some(socket.local_addr().ok()?.ip().to_string())
    };
    route("0.0.0.0", "1.1.1.1")
        .or_else(|| route("::", "2606:4700:4700::1111"))
        .unwrap_or("0.0.0.0".into())
}

#[derive(Default)]
pub struct Sampler {
    last_cpu: (u64, u64),
}

impl Sampler {
    pub fn sample(&mut self, data: &Path) -> Map<String, Value> {
        let cpu = cpu_times(&read("/proc/stat")).unwrap_or_default();
        let (busy, total) = (cpu.0.saturating_sub(self.last_cpu.0), cpu.1.saturating_sub(self.last_cpu.1));
        self.last_cpu = cpu;
        let uptime = read("/proc/uptime");
        let values = json!({
            "hostname": read("/proc/sys/kernel/hostname").trim(),
            "ip": address(),
            "uptime_s": uptime.split('.').next().and_then(|s| s.parse::<u64>().ok()),
            "cpu_pct": tenths(busy as f64 * 100.0 / total.max(1) as f64),
            "mem_pct": memory_percent(&read("/proc/meminfo")),
            "cpu_temp_c": temperature(),
            "data_disk_pct": disk_percent(data),
            "root_readonly": root_is_protected(&read("/proc/mounts")),
        });
        match values {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_kernel_files() {
        assert_eq!(cpu_times("cpu  10 5 5 70 10 0 0 0 0 0\ncpu0 1"), Some((20, 100)));
        assert_eq!(cpu_times(""), None);
        assert_eq!(
            memory_percent("MemTotal:  8000 kB\nMemFree: 1 kB\nMemAvailable:   6000 kB"),
            Some(25.0)
        );
        assert!(root_is_protected("/dev/sda1 / ext4 rw 0 0\noverlay / overlay rw,x 0 0"));
        assert!(root_is_protected("/dev/sda1 / ext4 ro,relatime 0 0"));
        assert!(!root_is_protected("/dev/sda1 / ext4 rw,errors=remount-ro 0 0"));
    }

    #[test]
    fn samples_this_machine() {
        let state = Sampler::default().sample(Path::new("/"));
        for key in ["uptime_s", "cpu_pct", "mem_pct", "data_disk_pct"] {
            assert!(state[key].is_number(), "{key} {}", state[key]);
        }
        assert!(state["mem_pct"].as_f64().unwrap() <= 100.0);
    }
}
