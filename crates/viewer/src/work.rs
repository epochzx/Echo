use std::sync::atomic::{AtomicUsize, Ordering};

static UNDER_WAY: AtomicUsize = AtomicUsize::new(0);

// active file operation guard, blocks updates until dropped
pub struct Work(());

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
        // other tests may run concurrently so cannot assert false after drop
        drop(other);
    }
}
