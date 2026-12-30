//! Which disks the installer may offer, and what is on them.
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;

/// The partitions of `preseed.cfg` need about 15 GB.
pub const MIN_GB: u64 = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct Disk {
    pub path: String,
    pub name: String,
    pub content: String,
}

/// The disk that the installer itself runs from, such as "sdb".
pub fn installer_disk() -> Option<String> {
    let mounts = fs::read_to_string("/proc/mounts").ok()?;
    let device = mounts.lines().find_map(|line| {
        let mut words = line.split(' ');
        let device = words.next()?.strip_prefix("/dev/")?;
        (words.next()? == "/cdrom").then(|| device.to_string())
    })?;
    // A partition is a folder inside the one of its disk.
    let path = fs::canonicalize(Path::new("/sys/class/block").join(&device)).ok()?;
    if path.join("partition").exists() {
        return path.parent()?.file_name()?.to_str().map(Into::into);
    }
    Some(device)
}

/// Built-in disks first, then those that are connected by USB. Without the stick of the installer,
/// removable ones and those that are too small.
pub fn find(sys: &Path, dev: &Path, installer: Option<&str>) -> Vec<Disk> {
    let mut found = vec![];
    for entry in fs::read_dir(sys).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
        let read = |file: &str| fs::read_to_string(path.join(file)).unwrap_or_default().trim().to_string();
        let kind = ["sd", "nvme", "mmcblk", "vd", "xvd", "hd"]
            .iter()
            .any(|kind| name.starts_with(kind));
        // mmcblk0boot0 and mmcblk0rpmb belong to the firmware.
        let firmware = name.starts_with("mmcblk") && !name[6..].bytes().all(|b| b.is_ascii_digit());
        let bytes = read("size").parse::<u64>().unwrap_or(0) * 512;
        let small = bytes < MIN_GB * 1_000_000_000 * 95 / 100;
        if !kind || firmware || small || read("removable") != "0" || read("ro") == "1" || installer == Some(&name) {
            continue;
        }
        let usb = fs::canonicalize(&path).is_ok_and(|path| path.to_string_lossy().contains("/usb"));
        let mut model = [read("device/model"), read("device/name")]
            .into_iter()
            .find(|model| !model.is_empty())
            .unwrap_or_else(|| name.clone());
        model.retain(|c| !c.is_control());
        let size = match (bytes + 500_000_000) / 1_000_000_000 {
            gb if gb >= 1000 => format!("{:.1} TB", bytes as f64 / 1e12),
            gb => format!("{gb} GB"),
        };
        let disk = Disk {
            path: format!("/dev/{name}"),
            name: format!("{model}, {size}{}", if usb { ", USB" } else { "" }),
            content: content(&path, dev, &name),
        };
        found.push((usb, name, disk));
    }
    found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    found.into_iter().map(|(.., disk)| disk).collect()
}

fn content(path: &Path, dev: &Path, name: &str) -> String {
    let partitions: Vec<String> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("partition").exists())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let systems: Vec<_> = partitions.iter().filter_map(|part| system(&dev.join(part))).collect();
    let system = ["Windows", "Linux", "macOS"].into_iter().find(|name| systems.contains(name));
    match (partitions.len(), system) {
        (0, _) => match self::system(&dev.join(name)) {
            Some(_) => "Data without partitions".into(),
            None => "No partitions".into(),
        },
        (1, Some(system)) => format!("{system}, 1 partition"),
        (1, None) => "1 partition".into(),
        (n, Some(system)) => format!("{system}, {n} partitions"),
        (n, None) => format!("{n} partitions"),
    }
}

/// Recognizes a file system by its signature.
fn system(device: &Path) -> Option<&'static str> {
    const SIGNATURES: [(u64, &[u8], &str); 9] = [
        (3, b"NTFS    ", "Windows"),
        (3, b"-FVE-FS-", "Windows"),
        (0x438, &[0x53, 0xEF], "Linux"),
        (0, b"XFSB", "Linux"),
        (0x10040, b"_BHRfS_M", "Linux"),
        (0, b"LUKS\xBA\xBE", "Linux"),
        (512, b"LABELONE", "Linux"),
        (32, b"NXSB", "macOS"),
        (1024, b"H+", "macOS"),
    ];
    let device = File::open(device).ok()?;
    SIGNATURES.into_iter().find_map(|(at, wanted, name)| {
        let mut bytes = [0; 8];
        let bytes = &mut bytes[..wanted.len()];
        device.read_exact_at(bytes, at).ok()?;
        (bytes == wanted).then_some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Machine(PathBuf);

    impl Machine {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("flk-disks-{name}-{}", std::process::id()));
            fs::create_dir_all(dir.join("sys")).unwrap();
            fs::create_dir_all(dir.join("dev")).unwrap();
            Self(dir)
        }

        fn disk(&self, name: &str, gb: u64, model: &str) -> PathBuf {
            let path = self.0.join("sys").join(name);
            fs::create_dir_all(path.join("device")).unwrap();
            for (file, value) in [
                ("size", (gb * 1_000_000_000 / 512).to_string()),
                ("removable", "0".into()),
                ("ro", "0".into()),
                ("device/model", format!("{model}   ")),
            ] {
                fs::write(path.join(file), value + "\n").unwrap();
            }
            path
        }

        fn partition(&self, disk: &str, name: &str, at: usize, signature: &[u8]) {
            let path = self.0.join("sys").join(disk).join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("partition"), "1\n").unwrap();
            let mut bytes = vec![0; 0x10100];
            bytes[at..at + signature.len()].copy_from_slice(signature);
            fs::write(self.0.join("dev").join(name), bytes).unwrap();
        }

        fn find(&self, installer: Option<&str>) -> Vec<Disk> {
            find(&self.0.join("sys"), &self.0.join("dev"), installer)
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn offers_only_disks_that_can_be_meant() {
        let m = Machine::new("offer");
        m.disk("nvme0n1", 256, "Example SSD");
        m.disk("sda", 64, "Stick of the installer");
        m.disk("sdc", 8, "Too small");
        m.disk("mmcblk0boot0", 64, "Firmware");
        m.disk("loop0", 64, "Loop");
        m.disk("sr0", 64, "Optical");
        fs::write(m.disk("sdd", 64, "Removable").join("removable"), "1\n").unwrap();
        fs::write(m.disk("sde", 64, "Read-only").join("ro"), "1\n").unwrap();
        let found = m.find(Some("sda"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            (found[0].path.as_str(), found[0].name.as_str()),
            ("/dev/nvme0n1", "Example SSD, 256 GB")
        );
        assert_eq!(found[0].content, "No partitions");
    }

    #[test]
    fn a_disk_that_is_sold_with_16_gb_is_enough() {
        let m = Machine::new("small");
        let path = m.disk("mmcblk0", 16, "");
        fs::write(path.join("size"), (15_600_000_000u64 / 512).to_string()).unwrap();
        fs::write(path.join("device/name"), "AB1234\n").unwrap();
        assert_eq!(m.find(None)[0].name, "AB1234, 16 GB");
    }

    #[test]
    fn says_what_is_on_the_disk() {
        let m = Machine::new("content");
        m.disk("sda", 2000, "Big");
        m.partition("sda", "sda1", 0, b"");
        assert_eq!(m.find(None)[0].content, "1 partition");
        m.partition("sda", "sda2", 0x438, &[0x53, 0xEF]);
        assert_eq!(m.find(None)[0].content, "Linux, 2 partitions");
        m.partition("sda", "sda3", 3, b"NTFS    ");
        assert_eq!(m.find(None)[0].content, "Windows, 3 partitions");
        assert_eq!(m.find(None)[0].name, "Big, 2.0 TB");
    }
}
