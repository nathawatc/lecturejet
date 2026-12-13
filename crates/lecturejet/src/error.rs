use lecturejet_app::{AnalyzeError, MediaError, PublicationError, RenderError};

pub(crate) struct CliError {
    pub(crate) code: i32,
    pub(crate) message: String,
}

impl CliError {
    pub(crate) fn workflow(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }

    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
        }
    }

    pub(crate) fn cancelled(message: impl Into<String>) -> Self {
        Self {
            code: 130,
            message: message.into(),
        }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::workflow(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::workflow(message)
    }
}

pub(crate) fn map_analyze_error(error: AnalyzeError) -> CliError {
    if matches!(error, AnalyzeError::Media(MediaError::Cancelled)) {
        CliError::cancelled("cancelled")
    } else {
        CliError::workflow(format!("analysis failed: {error:?}"))
    }
}

pub(crate) fn map_render_error(error: RenderError) -> CliError {
    if matches!(
        error,
        RenderError::Media(MediaError::Cancelled)
            | RenderError::Publication(PublicationError::Cancelled)
    ) {
        CliError::cancelled("cancelled")
    } else {
        CliError::workflow(format!("render failed: {error:?}"))
    }
}
