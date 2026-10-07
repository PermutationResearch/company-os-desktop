//! Local speech-to-text for the composer.
//!
//! Audio is captured and recognized on device by Apple's Speech framework.
//! A recognition request is rejected unless the current locale advertises
//! on-device support; this module has no network transcription path.

use tokio::sync::mpsc;

#[cfg(target_os = "macos")]
#[path = "voice/macos.rs"]
mod macos;

#[derive(Debug, Clone)]
pub enum Event {
    Recording,
    Transcribing,
    Recognized(String),
    Failed(String),
}

#[cfg(target_os = "macos")]
pub struct Session {
    control: std::sync::mpsc::Sender<macos::Control>,
}

#[cfg(target_os = "macos")]
impl Session {
    /// Stop recording and finish the on-device recognition request.
    pub fn stop(&self) {
        let _ = self.control.send(macos::Control::Stop);
    }

    /// Discard the in-flight recognition request without inserting text.
    pub fn cancel(&self) {
        let _ = self.control.send(macos::Control::Cancel);
    }
}

#[cfg(target_os = "macos")]
impl Drop for Session {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Start microphone capture. The returned session owns cancellation; dropping
/// it always stops capture and discards any uncommitted recognition result.
#[cfg(target_os = "macos")]
pub fn start() -> Result<(Session, mpsc::UnboundedReceiver<Event>), String> {
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (control_tx, control_rx) = std::sync::mpsc::channel();
    let callback_tx = control_tx.clone();
    std::thread::Builder::new()
        .name("zeron-voice-dictation".into())
        .spawn(move || macos::run(control_rx, callback_tx, events_tx))
        .map_err(|error| format!("Could not start voice input: {error}"))?;
    Ok((
        Session {
            control: control_tx,
        },
        events_rx,
    ))
}

/// Voice input currently requires the macOS on-device Speech framework.
#[cfg(not(target_os = "macos"))]
pub fn start() -> Result<(Session, mpsc::UnboundedReceiver<Event>), String> {
    Err("Local voice input is currently available on macOS only.".into())
}

#[cfg(not(target_os = "macos"))]
pub struct Session;

// `start` never returns a session off macOS; these keep the shared composer
// code compiling there.
#[cfg(not(target_os = "macos"))]
impl Session {
    pub fn stop(&self) {}

    pub fn cancel(&self) {}
}
