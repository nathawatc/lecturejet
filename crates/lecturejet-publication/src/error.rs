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
        match self {
            Self::Io(error) => write!(f, "filesystem operation failed: {error}"),
            Self::NotRegularInput => f.write_str("input is not a regular file"),
            Self::DestinationExists => f.write_str("destination already exists"),
            Self::DestinationHasUnsupportedType => f.write_str("destination is not a regular file"),
            Self::InputChanged => f.write_str("input changed during processing"),
            Self::Cancelled => f.write_str("publication cancelled before commit"),
            Self::AlreadyCommitted => f.write_str("publication commit was already consumed"),
            Self::InvalidDestination => f.write_str("destination parent or name is invalid"),
            Self::Writer(message) => write!(f, "stage writer failed: {message}"),
        }
    }
}

impl std::error::Error for PublicationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for PublicationError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
