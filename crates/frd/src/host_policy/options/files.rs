//! Local collision preference carried all the way into the pinned disk owner.
use super::{ConflictPolicy, Error, RunOptions};
use crate::native_files::{Directory, DirectoryRefusal, Limits};

pub(super) fn parse_conflict(value: &str) -> Result<ConflictPolicy, Error> {
    match value {
        "reject" => Ok(ConflictPolicy::Reject),
        "keep-both" => Ok(ConflictPolicy::KeepBoth),
        _ => Err(Error::InvalidArgument),
    }
}
impl RunOptions {
    /// A host selection is consumed once. Never persist it in a restartable
    /// daemon or infer control consent from a source path.
    pub fn validate_file_send(&self) -> Result<(), Error> {
        self.validate_folder_sync()?;
        if let Some(target) = &self.send_control {
            // Both native Unix hosts use the same bounded command protocol.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let valid = crate::native_files::local::validate_target(target).is_ok();
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let valid = {
                let _ = target;
                false
            };
            if !valid {
                return Err(Error::InvalidArgument);
            }
            if !self.send.is_empty() || !self.once || self.input_agent.is_none() {
                return Err(Error::InvalidArgument);
            }
        }
        if self.send.is_empty() {
            return Ok(());
        }
        // Unix hosts name their input executor; Windows opts into the same
        // controlled share with --control and uses frd's own executable. The
        // selection itself cannot enable either form of control.
        if !self.once
            || (self.input_agent.is_none() && !self.control)
            || self.send.len() > crate::native_files::MAX_SENDS
            || self.send.iter().any(|path| {
                !path.is_absolute()
                    || path
                        .components()
                        .any(|part| part == std::path::Component::ParentDir)
            })
        {
            return Err(Error::InvalidArgument);
        }
        Ok(())
    }

    fn validate_folder_sync(&self) -> Result<(), Error> {
        let directions =
            usize::from(self.sync_source.is_some()) + usize::from(self.sync_destination.is_some());
        if (directions != 0) != self.sync_job.is_some()
            || (directions == 2) != self.receive_sync_job.is_some()
            || self
                .receive_sync_job
                .is_some_and(|job| job == 0 || Some(job) == self.sync_job)
            || (directions == 0
                && self.sync_job_mode == fr_wire::sync_job_state::JobMode::Recursive)
            || (directions != 2
                && self.receive_sync_job_mode == fr_wire::sync_job_state::JobMode::Recursive)
        {
            return Err(Error::InvalidArgument);
        }
        if directions == 0 {
            return Ok(());
        }
        if self.sync_destination.is_some()
            && (self.files.is_some() || self.files_conflict != Some(ConflictPolicy::KeepBoth))
        {
            return Err(Error::InvalidArgument);
        }
        if !cfg!(any(target_os = "linux", target_os = "macos"))
            || self.sync_job == Some(0)
            || !self.once
            || self.input_agent.is_none()
            || (self.sync_source.is_some()
                && (!self.send.is_empty() || self.send_control.is_some()))
            || self
                .sync_source
                .iter()
                .chain(self.sync_destination.iter())
                .any(|path| {
                    !path.is_absolute()
                        || path.as_os_str().len() > 4096
                        || path
                            .components()
                            .any(|part| part == std::path::Component::ParentDir)
                })
        {
            return Err(Error::InvalidArgument);
        }
        Ok(())
    }

    /// Reject orphaned file settings for programmatic callers as well as CLI
    /// input. No spelling can select replacement, merging or automatic resume.
    pub fn file_conflict_policy(&self) -> Result<ConflictPolicy, Error> {
        if self.files.is_none()
            && self.sync_destination.is_none()
            && (self.files_conflict.is_some()
                || self.files_max_file_bytes.is_some()
                || self.files_max_session_bytes.is_some())
        {
            return Err(Error::InvalidArgument);
        }
        Ok(self.files_conflict.unwrap_or_default())
    }

    /// The actual `frd run` setup path, before desktop/worker/network startup.
    /// Selecting keep-both never opens a directory by itself. This creates no
    /// receive permission beyond the existing explicit directory configuration;
    /// the original control attachment and its separate file grant still apply.
    pub fn open_files(&self) -> Result<Option<Directory>, DirectoryRefusal> {
        let conflict = self
            .file_conflict_policy()
            .map_err(|_| DirectoryRefusal::Limits)?;
        self.validate_folder_sync()
            .map_err(|_| DirectoryRefusal::Limits)?;
        let Some(path) = self.files.as_ref().or(self.sync_destination.as_ref()) else {
            return Ok(None);
        };
        let defaults = Limits::default();
        let limits = Limits {
            max_file_bytes: self.files_max_file_bytes.unwrap_or(defaults.max_file_bytes),
            max_session_bytes: self
                .files_max_session_bytes
                .unwrap_or(defaults.max_session_bytes),
        };
        let directory = Directory::open(path, limits)?.with_conflict_policy(conflict);
        if self.sync_destination.is_some() {
            let (job_id, mode) = if self.sync_source.is_some() {
                (self.receive_sync_job, self.receive_sync_job_mode)
            } else {
                (self.sync_job, self.sync_job_mode)
            };
            let job_id = job_id.ok_or(DirectoryRefusal::Limits)?;
            directory
                .with_sync_job_mode(job_id, mode)
                .map(Some)
                .map_err(|_| DirectoryRefusal::Limits)
        } else {
            Ok(Some(directory))
        }
    }
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
