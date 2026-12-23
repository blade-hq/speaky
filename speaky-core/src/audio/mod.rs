mod meter;
mod recorder;
#[cfg(any(target_os = "macos", all(windows, feature = "windows-hands-free")))]
pub(crate) mod reference;

pub use meter::VoiceActivity;
pub use recorder::{AudioRecorder, PreviewAudio};
