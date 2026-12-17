//! In a dark wake macOS wakes for a few seconds with the screen off (Power Nap) and sleeps again;
//! graphics capability is on only in a full wake.

use std::process::Command;

/// `kIOPMSystemCapabilityGraphics`.
const GRAPHICS: u64 = 0x2;

/// Says yes when it can't tell, so jobs never stop for good over a missing answer.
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

/// On battery below 20%. No when it can't tell.
pub(crate) fn low_battery() -> bool {
    match Command::new("/usr/bin/pmset").args(["-g", "batt"]).output() {
        Ok(out) if out.status.success() => battery_low(&String::from_utf8_lossy(&out.stdout)),
        _ => false,
    }
}

/// `Now drawing from 'Battery Power'` and ` 17%;` out of `pmset -g batt`.
fn battery_low(listing: &str) -> bool {
    if !listing.contains("'Battery Power'") {
        return false;
    }
    let percent = listing.split_whitespace().find_map(|w| {
        w.trim_end_matches(';')
            .strip_suffix('%')?
            .parse::<u32>()
            .ok()
    });
    percent.is_some_and(|p| p < 20)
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
    use super::{battery_low, graphics_on};

    #[test]
    fn low_battery_is_on_battery_under_twenty() {
        let batt = |source: &str, pct: u32| {
            format!(
                "Now drawing from '{source}'\n -InternalBattery-0 (id=1)\t{pct}%; discharging; 1:00 remaining present: true\n"
            )
        };
        assert!(battery_low(&batt("Battery Power", 19)));
        assert!(!battery_low(&batt("Battery Power", 20)));
        assert!(!battery_low(&batt("AC Power", 5)));
        assert!(!battery_low("Now drawing from 'AC Power'\n"));
    }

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
