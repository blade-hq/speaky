//! CPAL 0.16 caches the process-wide IMMDeviceEnumerator in the first
//! caller's COM apartment. The caller can be a short-lived settings or
//! recording task. Keep every device and stream on one long-lived thread
//! so that apartment never disappears between queries (RustAudio/cpal#1302).
use super::Endpoint;
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{mpsc, OnceLock},
    thread,
};
use uuid::Uuid;

type Devices = HashMap<Uuid, Endpoint>;
type Job = Box<dyn FnOnce(&mut Devices) + Send>;

fn dispatch<T: Send + 'static>(
    operation: impl FnOnce(&mut Devices) -> T + Send + 'static,
) -> Result<T, String> {
    static WORKER: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();
    let queue = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("speaky-wasapi".into())
            .spawn(move || {
                let mut devices = Devices::new();
                for job in rx {
                    // A driver can vanish during enumeration. Keep the owner
                    // alive even when CPAL panics while reading its properties.
                    if catch_unwind(AssertUnwindSafe(|| job(&mut devices))).is_err() {
                        log::error!("Windows audio device operation failed");
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(tx)
    });
    let (tx, rx) = mpsc::channel();
    queue
        .as_ref()
        .map_err(Clone::clone)?
        .send(Box::new(move |devices| {
            let _ = tx.send(operation(devices));
        }))
        .map_err(|_| "Windows 音频线程已退出。")?;
    rx.recv().map_err(|_| "读取 Windows 音频设备失败。".into())
}

pub(super) fn query<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    dispatch(move |_| f())
}

// Only this identifier crosses threads. Even Drop must release the COM
// objects on their owner, including when a pending session is cancelled.
pub(super) struct Input(Uuid);

impl Input {
    pub(super) fn new(f: impl FnOnce() -> Endpoint + Send + 'static) -> Result<Self, String> {
        let id = Uuid::new_v4();
        dispatch(move |devices| {
            devices.insert(id, f());
        })?;
        Ok(Self(id))
    }

    pub(super) fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Endpoint) -> T + Send + 'static,
    ) -> Result<T, String> {
        let id = self.0;
        dispatch(move |devices| devices.get_mut(&id).map(f))?
            .ok_or_else(|| "Windows 录音会话已结束。".into())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let id = self.0;
        let _ = dispatch(move |devices| {
            devices.remove(&id);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioRecorder;

    #[test]
    fn enumeration_survives_short_lived_callers() {
        let owner = query(|| thread::current().id()).unwrap();
        for _ in 0..6 {
            let recorder = thread::spawn(move || {
                assert_ne!(owner, thread::current().id());
                let _ = AudioRecorder::get_devices();
                let _ = AudioRecorder::default_input_name();
                AudioRecorder::new(None, 1.0).unwrap()
            })
            .join()
            .unwrap();
            let id = recorder.input.0;
            assert_eq!(
                recorder.input.with(|_| thread::current().id()).unwrap(),
                owner
            );
            let _ = recorder.input_name();
            drop(recorder);
            assert!(!dispatch(move |devices| devices.contains_key(&id)).unwrap());
        }
    }
}
