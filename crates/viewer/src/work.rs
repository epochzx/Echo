//! Work on clips' files that the viewer is not to be ended in the middle of: a clip being
//! saved, cropped, compressed or restored, whoever asked for it and whatever the window
//! shows by now.

use std::sync::atomic::{AtomicUsize, Ordering};

static UNDER_WAY: AtomicUsize = AtomicUsize::new(0);

/// Held for as long as a piece of it goes on.
pub struct Work(());

/// Work begins, and goes on until what is given back is dropped.
#[must_use = "the work is over once this is dropped"]
pub fn begin() -> Work {
    UNDER_WAY.fetch_add(1, Ordering::AcqRel);
    Work(())
}

impl Drop for Work {
    fn drop(&mut self) {
        UNDER_WAY.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether any of it is going on.
pub fn under_way() -> bool {
    UNDER_WAY.load(Ordering::Acquire) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_under_way_until_the_last_of_it_is_over() {
        let (one, other) = (begin(), begin());
        assert!(under_way());
        drop(one);
        assert!(under_way());
        // Not that none is after: other tests save clips beside this one.
        drop(other);
    }
}
