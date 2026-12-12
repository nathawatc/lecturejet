#![allow(unused_crate_dependencies)]

fn main() {
    let _ = std::any::TypeId::of::<lecturejet_app::AnalysisJob>();
    let _ = std::any::TypeId::of::<lecturejet_cli::Arguments>();
    let _ = std::any::TypeId::of::<lecturejet_ui::ProgressMode>();
    let _ = std::any::TypeId::of::<lecturejet_core::SourceTime>();
    let _ = signal_hook::consts::SIGINT;
    println!("lecturejet Rust workspace is initialized");
}
