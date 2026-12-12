use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize)]
pub struct Report<T: Serialize> {
    pub schema_version: u8,
    pub command: &'static str,
    pub status: &'static str,
    pub result: T,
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

pub fn encode_report<T: Serialize>(report: &Report<T>) -> Result<String, serde_json::Error> {
    serde_json::to_string(report)
}
