//! Whether the Mac is fully awake. In a dark wake macOS wakes for a few
//! seconds with the screen off, as Power Nap does to sync mail with the
//! lid closed, and sleeps again. The power manager's system capabilities
//! say which: graphics is on only in a full wake.

use std::process::Command;

/// `kIOPMSystemCapabilityGraphics`.
const GRAPHICS: u64 = 0x2;

/// Whether the Mac is fully awake. Says yes when it can't tell, so jobs
/// never stop for good over a missing answer.
pub(crate) fn fully_awake() -> bool {
    let out = Command::new("/usr/sbin/ioreg")
        .args([
            "-r",
            "-n",
            "IOPMrootDomain",
            "-d1",
            "-k",
            "System Capabilities",
        ])
        .output();
    match out {
        Ok(out) if out.status.success() => {
            graphics_on(&String::from_utf8_lossy(&out.stdout)).unwrap_or(true)
        }
        _ => true,
    }
}

/// Reads `"System Capabilities" = 15` out of `ioreg`'s listing.
fn graphics_on(listing: &str) -> Option<bool> {
    let line = listing
        .lines()
        .find(|l| l.contains("\"System Capabilities\""))?;
    let value: u64 = line.split('=').nth(1)?.trim().parse().ok()?;
    Some(value & GRAPHICS != 0)
}

#[cfg(test)]
mod tests {
    use super::graphics_on;

    #[test]
    fn a_full_wake_has_graphics_and_a_dark_wake_doesnt() {
        let listing = |caps: &str| {
            format!(
                "+-o IOPMrootDomain  <class IOPMrootDomain>\n    {{\n      \"System Capabilities\" = {caps}\n    }}\n"
            )
        };
        assert_eq!(graphics_on(&listing("15")), Some(true));
        assert_eq!(
            graphics_on(&listing("13")),
            Some(false),
            "CPU, audio, network"
        );
        assert_eq!(graphics_on(&listing("9")), Some(false));
        assert_eq!(graphics_on("nothing here"), None);
        assert_eq!(graphics_on(&listing("lots")), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn this_mac_reads_as_awake_while_tests_run() {
        assert!(super::fully_awake());
    }
}
