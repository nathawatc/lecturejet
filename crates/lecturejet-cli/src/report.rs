use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct Report {
    pub schema_version: u8,
    pub command: &'static str,
    pub status: &'static str,
    /// A serialized JSON value. Keeping this as an owned string prevents the
    /// CLI crate's public API from requiring serde traits or error types.
    pub result: String,
    pub diagnostics: Vec<Diagnostic>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub phase: String,
    pub message: String,
    pub remediation: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct AnalysisReport {
    pub observed_samples: u64,
    pub kept_samples: u64,
    pub removed_samples: u64,
    pub cuts: usize,
    pub all_silent: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct ProbeReport {
    pub duration_nanos: Option<u64>,
    pub audio_streams: usize,
    pub video_streams: usize,
    pub seekable: bool,
    pub selected_audio: usize,
    pub missing_plugins: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportEncodingError(String);

impl std::fmt::Display for ReportEncodingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReportEncodingError {}

#[derive(Serialize)]
struct WireReport<'a> {
    schema_version: u8,
    command: &'static str,
    status: &'static str,
    #[serde(borrow)]
    result: &'a serde_json::value::RawValue,
    diagnostics: &'a [Diagnostic],
}

pub fn encode_report(report: &Report) -> Result<String, ReportEncodingError> {
    let result = serde_json::value::RawValue::from_string(report.result.clone())
        .map_err(|error| ReportEncodingError(error.to_string()))?;
    serde_json::to_string(&WireReport {
        schema_version: report.schema_version,
        command: report.command,
        status: report.status,
        result: &result,
        diagnostics: &report.diagnostics,
    })
    .map_err(|error| ReportEncodingError(error.to_string()))
}
