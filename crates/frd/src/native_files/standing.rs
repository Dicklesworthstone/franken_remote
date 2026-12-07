//! Root identities retained by each original standing file direction.
use fr_files::{
    receive::DropDirectory,
    sync::{LiveError, SourceConfig, SourceRoot},
};

#[derive(Clone)]
pub(crate) enum JobRoot {
    Source(SourceRoot),
    Receive(u64, DropDirectory),
}
impl JobRoot {
    pub(crate) fn source(source: &SourceConfig) -> Self {
        Self::Source(source.root_guard())
    }
    pub(crate) fn receive(id: u64, directory: &DropDirectory) -> Self {
        Self::Receive(id, directory.clone())
    }
    pub(crate) fn check_pair(&self, other: &Self) -> Result<(), LiveError> {
        let (source, id, destination) = self.endpoints(other)?;
        source.check_destination(id, destination)
    }
    pub(crate) fn pair(&self, other: &Self) -> Result<(), LiveError> {
        let (source, id, destination) = self.endpoints(other)?;
        source.pair_destination(id, destination)
    }
    fn endpoints<'a>(
        &'a self,
        other: &'a Self,
    ) -> Result<(&'a SourceRoot, u64, &'a DropDirectory), LiveError> {
        match (self, other) {
            (Self::Source(source), Self::Receive(id, destination))
            | (Self::Receive(id, destination), Self::Source(source)) => {
                Ok((source, *id, destination))
            }
            _ => Err(LiveError::InvalidConfig),
        }
    }
}
