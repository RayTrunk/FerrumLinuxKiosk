//! Switches a TV over HDMI-CEC, or a monitor over DDC/CI. Both are commands to the display itself.
use crate::config::{Config, OffMethod};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Mutex;

/// A monitor that does not answer is not asked again, every attempt takes seconds.
static DDC_SILENT: AtomicBool = AtomicBool::new(false);
/// Commands must not overtake each other.
static ORDER: Mutex<()> = Mutex::const_new(());

pub fn cec_adapters() -> Vec<String> {
    let entries = std::fs::read_dir("/dev").into_iter().flatten().flatten();
    let mut names: Vec<_> = entries.map(|e| e.path().to_string_lossy().into_owned()).collect();
    names.retain(|n| n.starts_with("/dev/cec"));
    names.sort();
    names
}

fn physical_address(info: &str) -> Option<&str> {
    let address = info.lines().find_map(|l| l.trim().strip_prefix("Physical Address"))?;
    Some(address.trim_start_matches([' ', ':'])).filter(|a| *a != "f.f.f.f")
}

async fn run(program: &str, args: &[&str]) -> Option<String> {
    let run = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(15), run).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn cec(adapter: &str, on: bool) {
    // Without an address of its own the adapter may not send anything.
    let info = run("cec-ctl", &["-d", adapter, "--playback", "-o", "FLK"])
        .await
        .unwrap_or_default();
    let message = if on { "--image-view-on" } else { "--standby" };
    if run("cec-ctl", &["-d", adapter, "-s", "--to", "0", message]).await.is_none() {
        eprintln!("[flk] The TV on {adapter} does not answer");
    }
    if let Some(address) = physical_address(&info).filter(|_| on) {
        // Makes the TV select this input.
        let source = format!("phys-addr={address}");
        run("cec-ctl", &["-d", adapter, "-s", "--to", "15", "--active-source", &source]).await;
    }
}

pub async fn switch(config: Config, on: bool) {
    let _turn = ORDER.lock().await;
    if matches!(config.off_method, OffMethod::Auto | OffMethod::Cec) {
        for adapter in cec_adapters() {
            cec(&adapter, on).await;
        }
    }
    if config.ddc && !DDC_SILENT.load(Ordering::Relaxed) {
        let value = if on { "01" } else { "04" };
        if run("ddcutil", &["setvcp", "D6", value]).await.is_none() {
            eprintln!("[flk] The monitor does not answer over DDC/CI, it will not be asked again");
            DDC_SILENT.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_input_of_the_tv() {
        let info = "Driver Info:\n\tDriver Name : vivid\n\tPhysical Address           : 1.0.0.0\n\tLogical Address Mask : 0x0010";
        assert_eq!(super::physical_address(info), Some("1.0.0.0"));
        assert_eq!(super::physical_address("\tPhysical Address : f.f.f.f"), None);
        assert_eq!(super::physical_address(""), None);
    }
}
