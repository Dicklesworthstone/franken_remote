//! Original picture and window identity at the final native presentation boundary.
//! The current snapshot is collected after native preparation; its live flag
//! comes from the original session control, never a second clock estimator.
#![forbid(unsafe_code)]

#[derive(Debug, Clone, Copy)]
pub(crate) struct Original {
    pub attempt: u64,
    pub frame: u64,
    pub display: (u32, u32),
    pub lifetime: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Current {
    pub attempt: u64,
    pub frame: u64,
    pub display: Option<(u32, u32)>,
    pub lifetime: u64,
    pub visible: bool,
    pub closing: bool,
    pub live: bool,
}

impl Original {
    fn permits(self, current: Current) -> bool {
        self.attempt != 0
            && self.frame != 0
            && self.display.0 != 0
            && self.display.1 != 0
            && self.lifetime != u64::MAX
            && current.attempt == self.attempt
            && current.frame == self.frame
            && current.display == Some(self.display)
            && current.lifetime == self.lifetime
            && current.visible
            && !current.closing
            && current.live
    }

    /// Collect current native-free evidence only at this final boundary.
    /// Submission's actual result survives a retirement during the native call;
    /// the caller must still perform its original post-submission cleanup.
    pub(crate) fn submit<T>(
        self,
        current: impl FnOnce() -> Current,
        native: impl FnOnce() -> T,
    ) -> Option<T> {
        self.permits(current()).then(native)
    }
}

#[cfg(test)]
mod tests {
    use super::{Current, Original};
    use std::cell::Cell;

    fn original() -> Original {
        Original {
            attempt: 1 << 44,
            frame: (1 << 44) | 0x11,
            display: (2560, 1440),
            lifetime: 4,
        }
    }

    fn current() -> Current {
        let original = original();
        Current {
            attempt: original.attempt,
            frame: original.frame,
            display: Some(original.display),
            lifetime: original.lifetime,
            visible: true,
            closing: false,
            live: true,
        }
    }

    #[test]
    fn final_authorization_precedes_exactly_one_native_submission() {
        let checked = Cell::new(false);
        let submitted = Cell::new(0);
        let result = original().submit(
            || {
                assert_eq!(submitted.get(), 0);
                checked.set(true);
                current()
            },
            || {
                assert!(checked.get());
                submitted.set(submitted.get() + 1);
                17
            },
        );
        assert_eq!(result, Some(17));
        assert_eq!(submitted.get(), 1);
    }

    #[test]
    fn every_original_scope_invalidation_prevents_submission_and_a_receipt() {
        let original = original();
        for current in [
            Current {
                attempt: original.attempt + (1 << 44),
                ..current()
            },
            Current {
                frame: original.frame + (1 << 44),
                ..current()
            },
            Current {
                display: None,
                ..current()
            },
            Current {
                display: Some((1920, 1080)),
                ..current()
            },
            Current {
                lifetime: original.lifetime + 1,
                ..current()
            },
            Current {
                visible: false,
                ..current()
            },
            Current {
                closing: true,
                ..current()
            },
            Current {
                live: false,
                ..current()
            },
        ] {
            let submitted = Cell::new(0);
            assert_eq!(
                original.submit(
                    || current,
                    || {
                        submitted.set(1);
                        17
                    }
                ),
                None,
                "{current:?}"
            );
            assert_eq!(submitted.get(), 0, "{current:?}");
        }
    }

    #[test]
    fn equal_dimensions_and_raw_frame_do_not_reauthorize_a_replacement() {
        let previous = original();
        let replacement = Current {
            attempt: previous.attempt + (1 << 44),
            frame: previous.frame + (1 << 44),
            ..current()
        };
        assert_eq!(replacement.display, Some(previous.display));
        assert!(previous.submit(|| replacement, || ()).is_none());
        let selected = Original {
            attempt: replacement.attempt,
            frame: replacement.frame,
            ..previous
        };
        assert_eq!(selected.submit(|| replacement, || 19), Some(19));
        assert!(selected.submit(current, || ()).is_none());
    }

    #[test]
    fn retirement_during_preparation_is_read_at_the_final_boundary() {
        let original = original();
        let live = Cell::new(current());
        assert!(original.permits(live.get()));
        let snapshot = || live.get();
        live.set(Current {
            live: false,
            ..live.get()
        });
        let submitted = Cell::new(false);
        assert!(original.submit(snapshot, || submitted.set(true)).is_none());
        assert!(!submitted.get());
    }

    #[test]
    fn empty_or_exhausted_original_scopes_never_submit() {
        for original in [
            Original {
                attempt: 0,
                ..original()
            },
            Original {
                frame: 0,
                ..original()
            },
            Original {
                display: (0, 1440),
                ..original()
            },
            Original {
                display: (2560, 0),
                ..original()
            },
            Original {
                lifetime: u64::MAX,
                ..original()
            },
        ] {
            let current = Current {
                attempt: original.attempt,
                frame: original.frame,
                display: Some(original.display),
                lifetime: original.lifetime,
                ..current()
            };
            assert!(original.submit(|| current, || ()).is_none());
        }
    }

    #[test]
    fn retirement_during_submission_preserves_its_actual_result() {
        let live = Cell::new(current());
        let result = original().submit(
            || live.get(),
            || {
                live.set(Current {
                    live: false,
                    ..live.get()
                });
                Err::<(), _>(23)
            },
        );
        assert_eq!(result, Some(Err(23)));
        assert!(
            !live.get().live,
            "the caller must still clean up this owner"
        );
    }
}
