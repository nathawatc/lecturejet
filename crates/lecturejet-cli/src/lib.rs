#![doc = "CLI parsing, configuration, validation, and versioned report DTO ownership."]

mod args;
mod config;
mod report;

pub use args::{
    AnalysisOptions, Arguments, Command, CommonOptions, CompletionShell, Container, DoctorOptions,
    FormatOptions, HardwarePolicy, OutputFormat, OutputOptions, ProfileOptions, ProgressMode,
    RenderOptions, VideoCodec, completions, root_help,
};
pub use config::{
    ConfigAnalysis, ConfigFile, ConfigRender, ResolvedAnalysis, ResolvedCommon, ResolvedProfile,
    ResolvedRender, container_from_extension, parse_config, resolve_common, resolve_doctor,
    resolve_render_for_output, validate_options, validate_output_container, validate_profile,
};
pub use report::{
    AnalysisReport, Diagnostic, ProbeReport, Report, ReportEncodingError, encode_report,
};
