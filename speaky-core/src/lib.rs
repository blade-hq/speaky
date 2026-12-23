pub mod audio;
pub mod config;
#[cfg(windows)]
pub mod dictation_target;
pub mod drafts;
pub mod engines;
pub mod history;
pub mod hotkey;
#[cfg(all(windows, feature = "local-packs"))]
pub mod local_models;
#[cfg(feature = "local-packs")]
pub mod model_packs;
pub mod pipeline;
pub mod playback;
pub mod polish;
pub mod polish_benchmark;
pub mod polish_preferences;
pub mod session;
pub mod terms;
pub mod wave;

#[cfg(all(windows, feature = "windows-hands-free"))]
mod voice_runtime;

#[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
pub mod hands_free;

#[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
pub mod speaker;

#[cfg(target_os = "macos")]
pub mod separation;
