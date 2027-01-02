pub(crate) fn file_open_parallelism(default_limit: usize, windows_limit: usize) -> usize {
    let available = std::thread::available_parallelism().map_or(1, usize::from);
    #[cfg(windows)]
    let available = restrict_to_affinity(available, process_affinity_mask());
    available.min(if cfg!(windows) {
        windows_limit
    } else {
        default_limit
    })
}

#[cfg(windows)]
fn process_affinity_mask() -> Option<usize> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};

    let mut process = 0;
    let mut system = 0;
    // SAFETY: the current process pseudo-handle needs no close. Both outputs
    // are distinct, writable pointer-sized integers valid for this call.
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
    (ok != 0).then_some(process)
}

#[cfg(any(windows, test))]
fn restrict_to_affinity(available: usize, mask: Option<usize>) -> usize {
    match mask {
        Some(bits) if bits != 0 => available.min(bits.count_ones() as usize),
        _ => available,
    }
}

#[cfg(test)]
mod tests {
    use super::restrict_to_affinity;

    #[test]
    fn process_mask_only_reduces_the_parallelism_estimate() {
        assert_eq!(restrict_to_affinity(24, Some(0b1000)), 1);
        assert_eq!(restrict_to_affinity(24, Some(0b1001)), 2);
        assert_eq!(restrict_to_affinity(2, Some(0b1111)), 2);
        assert_eq!(restrict_to_affinity(8, Some(0)), 8);
        assert_eq!(restrict_to_affinity(8, None), 8);
    }
}
