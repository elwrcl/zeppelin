//! cpu check at startup. `is_x86_feature_detected!` is useless here:
//! the build already has `target-cpu=ivybridge`, so it always returns true.

use std::arch::x86_64::{__cpuid, _xgetbv};

const OSXSAVE: u32 = 1 << 27;
const NEEDED: [(u32, &str); 4] = [
    (1 << 20, "SSE4.2"),
    (1 << 23, "POPCNT"),
    (1 << 28, "AVX"),
    (1 << 29, "F16C"),
];

fn missing(ecx: u32) -> Vec<&'static str> {
    let absent = NEEDED.iter().filter(|(bit, _)| ecx & bit == 0);
    absent.map(|&(_, name)| name).collect()
}

#[target_feature(enable = "xsave")]
fn os_saves_ymm() -> bool {
    unsafe { _xgetbv(0) & 6 == 6 }
}

/// reports by name the commands the kernel needs that are missing.
pub fn check() -> Result<(), String> {
    let ecx = __cpuid(1).ecx;
    let absent = missing(ecx);
    if !absent.is_empty() {
        return Err(format!("this CPU lacks: {}", absent.join(", ")));
    }
    if ecx & OSXSAVE == 0 || !unsafe { os_saves_ymm() } {
        return Err("the kernel does not save AVX registers".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_features_are_named() {
        assert_eq!(missing(0), ["SSE4.2", "POPCNT", "AVX", "F16C"]);
        assert_eq!(missing(!(1 << 28)), ["AVX"]);
    }
}
