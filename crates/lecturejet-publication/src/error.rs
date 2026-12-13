use std::io;

#[derive(Debug)]
pub enum PublicationError {
    Io(io::Error),
    NotRegularInput,
    DestinationExists,
    DestinationHasUnsupportedType,
    InputChanged,
    Cancelled,
    AlreadyCommitted,
    InvalidDestination,
    Writer(String),
}

impl std::fmt::Display for PublicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PublicationError {}

impl From<io::Error> for PublicationError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
