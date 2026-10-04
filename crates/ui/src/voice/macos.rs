use std::ffi::CStr;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use block::ConcreteBlock;
use objc::rc::{StrongPtr, autoreleasepool};
use objc::runtime::Object;
use objc::{class, msg_send, sel, sel_impl};
use tokio::sync::mpsc;

use super::Event;

const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(90);
const RECOGNITION_TIMEOUT: Duration = Duration::from_secs(20);

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

#[link(name = "Speech", kind = "framework")]
unsafe extern "C" {}

#[derive(Debug)]
pub(super) enum Control {
    Stop,
    Cancel,
    RecognitionFinished(Result<String, String>),
}

pub(super) fn run(
    controls: std_mpsc::Receiver<Control>,
    callback_sender: std_mpsc::Sender<Control>,
    events: mpsc::UnboundedSender<Event>,
) {
    let result = autoreleasepool(|| capture(controls, callback_sender, &events));
    if let Err(message) = result {
        let _ = events.send(Event::Failed(message));
    }
}

fn capture(
    controls: std_mpsc::Receiver<Control>,
    callback_sender: std_mpsc::Sender<Control>,
    events: &mpsc::UnboundedSender<Event>,
) -> Result<(), String> {
    request_microphone_access()?;
    request_speech_access()?;

    unsafe {
        let locale: *mut Object = msg_send![class!(NSLocale), currentLocale];
        if locale.is_null() {
            return Err("Could not determine the system speech locale.".into());
        }
        let recognizer_alloc: *mut Object = msg_send![class!(SFSpeechRecognizer), alloc];
        let recognizer_raw: *mut Object = msg_send![recognizer_alloc, initWithLocale: locale];
        if recognizer_raw.is_null() {
            return Err("On-device speech recognition is unavailable for this locale.".into());
        }
        let recognizer = StrongPtr::new(recognizer_raw);
        let available: bool = msg_send![*recognizer, isAvailable];
        if !available {
            return Err("Speech recognition is currently unavailable.".into());
        }
        let supports_on_device_selector = sel!(supportsOnDeviceRecognition);
        let supports_property: bool =
            msg_send![*recognizer, respondsToSelector: supports_on_device_selector];
        if !supports_property {
            return Err("This macOS version cannot confirm on-device recognition support.".into());
        }
        let supports_on_device: bool = msg_send![*recognizer, supportsOnDeviceRecognition];
        if !supports_on_device {
            return Err("On-device speech recognition is unavailable for this locale.".into());
        }

        let request_raw: *mut Object =
            msg_send![class!(SFSpeechAudioBufferRecognitionRequest), new];
        if request_raw.is_null() {
            return Err("Could not prepare on-device speech recognition.".into());
        }
        let request = StrongPtr::new(request_raw);
        let requires_on_device_selector = sel!(setRequiresOnDeviceRecognition:);
        let supports_requirement: bool =
            msg_send![*request, respondsToSelector: requires_on_device_selector];
        if !supports_requirement {
            return Err("This macOS version cannot require on-device recognition.".into());
        }
        let _: () = msg_send![*request, setRequiresOnDeviceRecognition: true];
        let _: () = msg_send![*request, setShouldReportPartialResults: false];

        let result_handler = ConcreteBlock::new(move |result: *mut Object, error: *mut Object| {
            if !error.is_null() {
                let message = ns_error_message(error, "On-device speech recognition failed.");
                let _ = callback_sender.send(Control::RecognitionFinished(Err(message)));
                return;
            }
            if result.is_null() {
                let _ = callback_sender.send(Control::RecognitionFinished(Err(
                    "Speech recognition returned no result.".into(),
                )));
                return;
            }
            let is_final: bool = msg_send![result, isFinal];
            if !is_final {
                return;
            }
            let transcription: *mut Object = msg_send![result, bestTranscription];
            let text: *mut Object = msg_send![transcription, formattedString];
            let transcript = ns_string(text);
            let completion = transcript
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| "No speech was recognized.".to_owned());
            let _ = callback_sender.send(Control::RecognitionFinished(completion));
        })
        .copy();
        let task_raw: *mut Object = msg_send![*recognizer,
            recognitionTaskWithRequest: *request
            resultHandler: &*result_handler
        ];
        if task_raw.is_null() {
            return Err("Could not start on-device speech recognition.".into());
        }
        let task = StrongPtr::new(task_raw);

        let engine_raw: *mut Object = msg_send![class!(AVAudioEngine), new];
        if engine_raw.is_null() {
            let _: () = msg_send![*task, cancel];
            return Err("Could not create the microphone audio engine.".into());
        }
        let engine = StrongPtr::new(engine_raw);
        let input_node: *mut Object = msg_send![*engine, inputNode];
        if input_node.is_null() {
            let _: () = msg_send![*task, cancel];
            return Err("No microphone input is available.".into());
        }
        let format: *mut Object = msg_send![input_node, outputFormatForBus: 0u32];
        if format.is_null() {
            let _: () = msg_send![*task, cancel];
            return Err("Could not read the microphone audio format.".into());
        }

        let request_pointer = *request as usize;
        let audio_tap = ConcreteBlock::new(move |buffer: *mut Object, _time: *mut Object| {
            if !buffer.is_null() {
                let request = request_pointer as *mut Object;
                let _: () = msg_send![request, appendAudioPCMBuffer: buffer];
            }
        })
        .copy();
        if cancellation_requested(&controls) {
            let _: () = msg_send![*task, cancel];
            return Ok(());
        }
        let _: () = msg_send![input_node,
            installTapOnBus: 0u32
            bufferSize: 1024u32
            format: format
            block: &*audio_tap
        ];

        let _: () = msg_send![*engine, prepare];
        let mut start_error: *mut Object = std::ptr::null_mut();
        let started: bool = msg_send![*engine, startAndReturnError: &mut start_error];
        if !started {
            let _: () = msg_send![input_node, removeTapOnBus: 0u32];
            let _: () = msg_send![*task, cancel];
            return Err(ns_error_message(
                start_error,
                "Could not start microphone capture.",
            ));
        }
        let _ = events.send(Event::Recording);

        loop {
            match controls.recv() {
                Ok(Control::Stop) => {
                    let _ = events.send(Event::Transcribing);
                    let _: () = msg_send![*engine, stop];
                    let _: () = msg_send![input_node, removeTapOnBus: 0u32];
                    let _: () = msg_send![*request, endAudio];
                    match controls.recv_timeout(RECOGNITION_TIMEOUT) {
                        Ok(Control::RecognitionFinished(Ok(transcript))) => {
                            let _ = events.send(Event::Recognized(transcript));
                        }
                        Ok(Control::RecognitionFinished(Err(message))) => {
                            return Err(message);
                        }
                        Ok(Control::Cancel) => {}
                        Ok(Control::Stop) => {}
                        Err(std_mpsc::RecvTimeoutError::Timeout) => {
                            return Err("On-device transcription took too long. Try again.".into());
                        }
                        Err(std_mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                    break;
                }
                Ok(Control::Cancel) | Err(std_mpsc::RecvError) => {
                    let _: () = msg_send![*engine, stop];
                    let _: () = msg_send![input_node, removeTapOnBus: 0u32];
                    let _: () = msg_send![*task, cancel];
                    break;
                }
                Ok(Control::RecognitionFinished(Err(message))) => return Err(message),
                Ok(Control::RecognitionFinished(Ok(_))) => {}
            }
        }
        let _: () = msg_send![*task, cancel];
    }
    Ok(())
}

fn cancellation_requested(controls: &std_mpsc::Receiver<Control>) -> bool {
    matches!(
        controls.try_recv(),
        Ok(Control::Stop | Control::Cancel) | Err(std_mpsc::TryRecvError::Disconnected)
    )
}

fn request_microphone_access() -> Result<(), String> {
    unsafe {
        let media_type = ns_string_owned("soun")?;
        let status: i64 = msg_send![class!(AVCaptureDevice),
            authorizationStatusForMediaType: *media_type
        ];
        match status {
            3 => Ok(()), // AVAuthorizationStatusAuthorized
            1 | 2 => Err("Microphone access is denied in macOS privacy settings.".into()),
            _ => {
                let (tx, rx) = std_mpsc::sync_channel(1);
                let completion = ConcreteBlock::new(move |granted: bool| {
                    let _ = tx.send(granted);
                })
                .copy();
                let _: () = msg_send![class!(AVCaptureDevice),
                    requestAccessForMediaType: *media_type
                    completionHandler: &*completion
                ];
                match rx.recv_timeout(AUTHORIZATION_TIMEOUT) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err("Microphone access was not granted.".into()),
                    Err(_) => Err("Timed out while requesting microphone access.".into()),
                }
            }
        }
    }
}

fn request_speech_access() -> Result<(), String> {
    unsafe {
        let status: i64 = msg_send![class!(SFSpeechRecognizer), authorizationStatus];
        match status {
            3 => Ok(()), // SFSpeechRecognizerAuthorizationStatusAuthorized
            1 | 2 => Err("Speech recognition access is denied in macOS privacy settings.".into()),
            _ => {
                let (tx, rx) = std_mpsc::sync_channel(1);
                let completion = ConcreteBlock::new(move |status: i64| {
                    let _ = tx.send(status);
                })
                .copy();
                let _: () =
                    msg_send![class!(SFSpeechRecognizer), requestAuthorization: &*completion];
                match rx.recv_timeout(AUTHORIZATION_TIMEOUT) {
                    Ok(3) => Ok(()),
                    Ok(_) => Err("Speech recognition access was not granted.".into()),
                    Err(_) => Err("Timed out while requesting speech recognition access.".into()),
                }
            }
        }
    }
}

fn ns_string_owned(value: &str) -> Result<StrongPtr, String> {
    let encoded = std::ffi::CString::new(value)
        .map_err(|_| "Could not prepare the system speech locale.".to_owned())?;
    unsafe {
        let result: *mut Object = msg_send![class!(NSString),
            stringWithUTF8String: encoded.as_ptr()
        ];
        if result.is_null() {
            Err("Could not prepare the system speech locale.".into())
        } else {
            let retained: *mut Object = msg_send![result, retain];
            Ok(StrongPtr::new(retained))
        }
    }
}

unsafe fn ns_string(value: *mut Object) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text: *const std::ffi::c_char = unsafe { msg_send![value, UTF8String] };
    if text.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(text) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

unsafe fn ns_error_message(error: *mut Object, fallback: &str) -> String {
    if error.is_null() {
        return fallback.into();
    }
    let description: *mut Object = unsafe { msg_send![error, localizedDescription] };
    unsafe { ns_string(description) }.unwrap_or_else(|| fallback.into())
}
