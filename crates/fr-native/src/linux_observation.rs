//! Conservative child-process projection of the ORIGINAL viewer observation.
//! This owner never stores pixels or creates/renews observation authority.
use frd::session_startup::{NativeObservationFence, StreamingViewerControl};
use std::{
    ffi::{c_int, c_void},
    os::fd::{FromRawFd, OwnedFd},
    ptr::NonNull,
    sync::{Arc, Mutex},
};

unsafe extern "C" {
    fn fr_observation_owner_new(out: *mut *mut c_void) -> c_int;
    fn fr_observation_owner_free(owner: *mut c_void);
    fn fr_observation_sample(out: *mut u64) -> c_int;
    fn fr_observation_publish(
        owner: *mut c_void,
        native_before: u64,
        local_at_us: u64,
        local_until_us: u64,
    ) -> c_int;
    fn fr_observation_stop(owner: *mut c_void);
    fn fr_observation_duplicate(owner: *const c_void) -> c_int;
}

pub(crate) struct Projection {
    native: NonNull<c_void>,
    publisher: Mutex<()>,
}
// SAFETY: this fixed native owner has only one serialized publisher. Its stop
// flag and published deadline are lock-free process-shared atomics. Stop and
// descriptor duplication never mutate publisher-only clock bookkeeping; Arc
// retains the mapping until every callback and publisher has finished.
unsafe impl Send for Projection {}
// SAFETY: see Send; native destruction requires the last Arc's unique ownership.
unsafe impl Sync for Projection {}

impl Projection {
    pub(crate) fn new(session: &StreamingViewerControl) -> Result<Arc<Self>, ()> {
        let mut native = std::ptr::null_mut();
        // SAFETY: valid output pointer; on success C transfers a unique owner.
        if unsafe { fr_observation_owner_new(&raw mut native) } == 0 {
            return Err(());
        }
        let projection = Arc::new(Self {
            native: NonNull::new(native).ok_or(())?,
            publisher: Mutex::new(()),
        });
        // The fence owns only this projection, never the session/control;
        // retaining it inside the original lifetime cannot form an Arc cycle.
        if !session.bind_observation_fence(projection.clone()) {
            projection.stop();
            return Err(());
        }
        Ok(projection)
    }

    pub(crate) fn duplicate_fd(&self) -> Result<OwnedFd, ()> {
        // SAFETY: live Arc owner; C returns a new owned CLOEXEC descriptor.
        let descriptor = unsafe { fr_observation_duplicate(self.native.as_ptr()) };
        if descriptor < 0 {
            return Err(());
        }
        // SAFETY: the successful native duplication transferred this exact fd.
        Ok(unsafe { OwnedFd::from_raw_fd(descriptor) })
    }
}
impl NativeObservationFence for Projection {
    fn publish(&self, original: &dyn Fn() -> Option<(u64, u64)>) -> bool {
        let Ok(_publisher) = self.publisher.lock() else {
            self.stop();
            return false;
        };
        let mut before = 0;
        // SAFETY: valid scalar output; no pointer or clock ownership escapes.
        if unsafe { fr_observation_sample(&raw mut before) } == 0 {
            self.stop();
            return false;
        }
        // Native time MUST be sampled before the original observation clock.
        // Transfer only its remaining duration, never compare unrelated origins.
        let Some((at, until)) = original() else {
            self.stop();
            return false;
        };
        // SAFETY: live Arc owner; publisher-only bookkeeping is mutex protected.
        unsafe { fr_observation_publish(self.native.as_ptr(), before, at, until) != 0 }
    }

    fn stop(&self) {
        // SAFETY: live Arc owner; C performs only one terminal atomic store.
        unsafe { fr_observation_stop(self.native.as_ptr()) };
    }
}
impl Drop for Projection {
    fn drop(&mut self) {
        // SAFETY: the last Arc owns destruction; C stops before unmapping/close.
        unsafe { fr_observation_owner_free(self.native.as_ptr()) };
    }
}
