//! Fallible atomic shared ownership for bounded guest-memory metadata.
use std::alloc::{alloc, dealloc, Layout};
use std::ptr::NonNull;
use std::sync::atomic::{fence, AtomicUsize, Ordering};

#[derive(Debug)]
struct SharedAllocation<T> {
    strong: AtomicUsize,
    value: T,
}

/// Fallible shared owner for sparse page slots. Slot creation returns an
/// allocation error before a guest-memory region is published.
#[derive(Debug)]
pub(crate) struct FallibleShared<T> {
    pointer: NonNull<SharedAllocation<T>>,
}

impl<T> FallibleShared<T> {
    pub(crate) fn try_new_with(
        value: T,
        allocate: impl FnOnce(Layout) -> *mut u8,
    ) -> Result<Self, T> {
        let layout = Layout::new::<SharedAllocation<T>>();
        let Some(pointer) = NonNull::new(allocate(layout).cast::<SharedAllocation<T>>()) else {
            return Err(value);
        };
        // SAFETY: pointer is a fresh allocation with the exact required layout.
        unsafe {
            pointer.as_ptr().write(SharedAllocation {
                strong: AtomicUsize::new(1),
                value,
            });
        }
        Ok(Self { pointer })
    }

    pub(crate) fn try_new(value: T) -> Result<Self, T> {
        Self::try_new_with(value, |layout| unsafe { alloc(layout) })
    }

    pub(crate) fn as_ptr(&self) -> *const T {
        // SAFETY: this owner keeps the allocation alive for the returned borrow.
        unsafe { &self.pointer.as_ref().value as *const T }
    }

    pub(crate) fn strong_count(owner: &Self) -> usize {
        // SAFETY: owner maintains a live strong reference to this allocation.
        unsafe { owner.pointer.as_ref().strong.load(Ordering::Acquire) }
    }
}

impl<T> Clone for FallibleShared<T> {
    fn clone(&self) -> Self {
        // SAFETY: self owns a live reference; atomic count protects concurrent clones/drops.
        let count = unsafe { self.pointer.as_ref().strong.try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |current| current.checked_add(1).filter(|next| *next <= isize::MAX as usize),
        ) };
        if count.is_err() {
            std::process::abort();
        }
        Self { pointer: self.pointer }
    }
}

impl<T> std::ops::Deref for FallibleShared<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: at least one strong owner exists while self is borrowed.
        unsafe { &self.pointer.as_ref().value }
    }
}

impl<T> Drop for FallibleShared<T> {
    fn drop(&mut self) {
        // SAFETY: this owner contributes exactly one strong reference.
        if unsafe { self.pointer.as_ref().strong.fetch_sub(1, Ordering::Release) } == 1 {
            fence(Ordering::Acquire);
            unsafe {
                std::ptr::drop_in_place(std::ptr::addr_of_mut!((*self.pointer.as_ptr()).value));
                dealloc(self.pointer.as_ptr().cast::<u8>(), Layout::new::<SharedAllocation<T>>());
            }
        }
    }
}

unsafe impl<T: Send> Send for FallibleShared<T> {}
unsafe impl<T: Send + Sync> Sync for FallibleShared<T> {}

