//! Offline speech worker, neural voice catalog, and high-accuracy ASR pipeline for Gestu.
pub mod asr_catalog;
pub mod audio;
pub mod catalog;
pub mod pack;
pub mod preprocess;
pub mod store;
mod worker;
pub use worker::{ListenOptions, SpeakOptions, run, run_listen_with_options, run_with_options};
pub const JENNY_LABEL: &str = "Jenny · Sherpa-ONNX";
pub const WORKER_ARG: &str = "--gestu-speech-worker";
