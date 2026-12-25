//! Speech recognition behind a common interface. For every backend it is fixed whether your audio leaves the computer.

use std::time::Duration;

use serde_json::Value;

use crate::{
    models::{MODELS, Model},
    settings::{Language, secret},
};

use super::mic::RATE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Computes on this computer.
    Local,
    /// Sends the audio to another computer.
    Cloud,
}

/// Converts audio (16 kHz, mono) into text.
pub trait Transcriber: Send {
    fn transcribe(&mut self, pcm: &[f32], language: Language) -> Result<String, String>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Backend {
    /// Stored like this in the settings.
    pub id: String,
    pub name: String,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Model(&'static Model),
    /// OpenAI-style endpoint: `whisper-server`, a Parakeet server or a cloud service
    Endpoint {
        url: String,
        model: String,
        key: Option<String>,
    },
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

impl Backend {
    /// What is available to choose. Cloud services only appear once their key is stored.
    pub fn all() -> Vec<Self> {
        let mut all: Vec<Self> = Vec::new();
        if cfg!(feature = "local-stt") {
            all.extend(MODELS.iter().map(|model| Self { id: model.id.into(), name: model.name.into(), kind: Kind::Model(model) }));
        }
        let mut endpoint = |id: &str, name: String, url: String, model: String, key| {
            all.push(Self { id: id.into(), name, kind: Kind::Endpoint { url, model, key } });
        };
        if let Some(url) = secret("STOOP_STT_URL") {
            let model = secret("STOOP_STT_MODEL").unwrap_or_else(|| "whisper-1".into());
            endpoint("endpoint", secret("STOOP_STT_NAME").unwrap_or_else(|| "My server".into()), url, model, secret("STOOP_STT_KEY"));
        }
        if let Some(key) = secret("GROQ_API_KEY") {
            let (url, model) = ("https://api.groq.com/openai/v1".into(), "whisper-large-v3-turbo".into());
            endpoint("groq", "Groq Whisper".into(), url, model, Some(key));
        }
        all
    }

    pub fn place(&self) -> Place {
        match &self.kind {
            Kind::Model(_) => Place::Local,
            Kind::Endpoint { url, .. } if is_loopback(url) => Place::Local,
            Kind::Endpoint { .. } => Place::Cloud,
        }
    }

    /// The model that still has to be loaded first.
    pub fn missing(&self) -> Option<&'static Model> {
        match self.kind {
            Kind::Model(model) if !model.exists() => Some(model),
            _ => None,
        }
    }

    /// How often a glance at a running sentence is worth it. Every glance at an endpoint is a request.
    pub fn glance(&self) -> Duration {
        Duration::from_millis(if matches!(self.kind, Kind::Model(_)) { 120 } else { 700 })
    }

    pub fn load(&self) -> Result<Box<dyn Transcriber>, String> {
        match &self.kind {
            #[cfg(feature = "local-stt")]
            Kind::Model(model) => Ok(Box::new(local::Local::load(model)?)),
            #[cfg(not(feature = "local-stt"))]
            Kind::Model(_) => Err("Not included in this build".into()),
            Kind::Endpoint { url, model, key } => Ok(Box::new(Endpoint::new(url, model, key.as_deref()))),
        }
    }
}

/// Only what safely stays on this computer is called "Local".
fn is_loopback(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

struct Endpoint {
    agent: ureq::Agent,
    url: String,
    model: String,
    key: Option<String>,
}

impl Endpoint {
    fn new(url: &str, model: &str, key: Option<&str>) -> Self {
        let agent = ureq::Agent::config_builder()
            .user_agent("stoop-ui")
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            // An endpoint on this computer should not send the audio outside via a redirect.
            .max_redirects(0)
            .build()
            .into();
        Self { agent, url: format!("{}/audio/transcriptions", url.trim_end_matches('/')), model: model.into(), key: key.map(Into::into) }
    }
}

impl Transcriber for Endpoint {
    fn transcribe(&mut self, pcm: &[f32], language: Language) -> Result<String, String> {
        const BOUNDARY: &str = "stoop-7f3a9c51e2d84b06";
        let mut body = Vec::new();
        let mut field = |name: &str, value: &str| {
            body.extend(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").bytes());
        };
        field("model", &self.model);
        field("response_format", "json");
        if let Some(code) = language.code() {
            field("language", code);
        }
        body.extend(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .bytes(),
        );
        body.extend(wav(pcm));
        body.extend(format!("\r\n--{BOUNDARY}--\r\n").bytes());
        let mut request = self.agent.post(&self.url).header("Content-Type", format!("multipart/form-data; boundary={BOUNDARY}"));
        if let Some(key) = &self.key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let mut response = request.send(&body[..]).map_err(|e| format!("Speech service: {e}"))?;
        let text = response.body_mut().read_to_string().map_err(|e| format!("Speech service: {e}"))?;
        let answer: Value = serde_json::from_str(&text).unwrap_or_default();
        match answer["text"].as_str() {
            Some(text) if response.status().is_success() => Ok(text.trim().into()),
            _ => {
                let why = answer["error"]["message"].as_str().unwrap_or("no text in the answer");
                Err(format!("Speech service: HTTP {}, {why}", response.status().as_u16()))
            }
        }
    }
}

fn wav(pcm: &[f32]) -> Vec<u8> {
    let size = pcm.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + size as usize);
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    // PCM, one channel
    out.extend([1, 0, 1, 0]);
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(pcm.iter().flat_map(|sample| ((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()));
    out
}

#[cfg(feature = "local-stt")]
pub mod local {
    use std::{path::Path, sync::Once};

    use transcribe_cpp::{Backend, Model as Weights, ModelOptions, RunOptions, Session, SessionOptions, VadSession};

    use super::*;

    fn weights(path: &Path, backend: Backend) -> Result<Weights, String> {
        static READY: Once = Once::new();
        READY.call_once(|| {
            transcribe_cpp::disable_logging();
            let _ = transcribe_cpp::init_backends_default();
        });
        Weights::load_with(path, &ModelOptions { backend, ..Default::default() })
            .map_err(|e| format!("The speech model does not load: {e}"))
    }

    /// Parakeet and Whisper, both via transcribe.cpp. On the graphics card if the build knows it.
    ///
    /// Every glance computes the whole audio again. None of the models in [`crate::models::MODELS`] can take it piece
    /// by piece: `Session::stream` answers `NotImplemented` (transcribe-cpp 0.6.0, `Capabilities::supports_streaming`).
    pub struct Local(Session);

    impl Local {
        pub fn load(model: &Model) -> Result<Self, String> {
            // Two cores stay free for the rest of the system.
            let threads = std::thread::available_parallelism().map_or(2, |count| count.get()).saturating_sub(2).clamp(2, 8);
            let options = SessionOptions { n_threads: threads as i32, ..Default::default() };
            let session = weights(&model.path(), Backend::Auto)?.session_with(&options).map_err(|e| e.to_string())?;
            let mut this = Self(session);
            // The graphics card compiles its programs on the first run, different ones depending on length. Without
            // this probe, the first "stop" costs up to five seconds.
            if cfg!(feature = "vulkan") {
                for length in [512, 768, 1024, 2048, 4096, 8192] {
                    let noise: Vec<f32> = (0..RATE as usize * length / 1000).map(|n| (n as f32 * n as f32 * 0.37).sin() * 0.05).collect();
                    let _ = this.transcribe(&noise, Language::Auto);
                }
            }
            Ok(this)
        }
    }

    impl Transcriber for Local {
        fn transcribe(&mut self, pcm: &[f32], language: Language) -> Result<String, String> {
            let options = RunOptions { language: language.code().map(Into::into), ..Default::default() };
            self.0.run(pcm, &options).map(|transcript| transcript.text.trim().into()).map_err(|e| format!("Speech recognition: {e}"))
        }
    }

    /// Detects in every frame whether someone is speaking. Always on the processor, for so little work the graphics
    /// card is not worth it.
    pub struct Vad(VadSession);

    impl Vad {
        pub fn load(model: &Model) -> Result<Self, String> {
            weights(&model.path(), Backend::Cpu)?.vad_session().map(Self).map_err(|e| e.to_string())
        }

        pub fn probability(&mut self, frame: &[f32]) -> f32 {
            self.0.stream_feed(frame).ok().and_then(|result| result.probs.last().copied()).unwrap_or(0.0)
        }

        pub fn reset(&mut self) {
            self.0.stream_reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    #[test]
    fn only_this_computer_counts_as_local() {
        for url in ["http://localhost:8080/v1", "http://127.0.0.1:8000", "http://[::1]:9000/v1", "http://127.0.0.53/"] {
            assert!(is_loopback(url), "{url}");
        }
        for url in [
            "https://api.groq.com/openai/v1",
            "http://192.168.1.5:8080",
            "http://localhost.evil.com",
            "http://localhost@evil.com/v1",
            "http://127.0.0.1.evil.com",
        ] {
            assert!(!is_loopback(url), "{url}");
        }
    }

    #[test]
    fn talks_to_an_openai_compatible_endpoint() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/", server.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let answers = [
                "HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\n{\"text\":\" Hallo.  \"}",
                "HTTP/1.1 401 Unauthorized\r\ncontent-length: 29\r\n\r\n{\"error\":{\"message\":\"falsch\"}}",
            ];
            answers.map(|answer| {
                let (mut stream, _) = server.accept().unwrap();
                let (mut request, mut buffer) = (Vec::new(), [0; 4096]);
                while !request.ends_with(b"51e2d84b06--\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    request.extend(&buffer[..count]);
                }
                stream.write_all(answer.as_bytes()).unwrap();
                String::from_utf8_lossy(&request).into_owned()
            })
        });
        let mut endpoint = Endpoint::new(&url, "whisper-1", Some("geheim"));
        assert_eq!(endpoint.transcribe(&[0.0; 160], Language::De), Ok("Hallo.".into()));
        let error = Endpoint::new(&url, "whisper-1", None).transcribe(&[0.0; 160], Language::Auto).unwrap_err();
        assert!(!error.contains("geheim"), "{error}");
        let [first, second] = handle.join().unwrap();
        assert!(first.starts_with("POST /v1/audio/transcriptions "));
        for part in ["Bearer geheim", "name=\"model\"\r\n\r\nwhisper-1", "name=\"language\"\r\n\r\nde", "RIFF"] {
            assert!(first.contains(part), "{part}");
        }
        assert!(!second.contains("name=\"language\"") && !second.to_lowercase().contains("authorization"));
    }

    #[test]
    fn wav_header() {
        let wav = wav(&[0.5, -2.0]);
        assert_eq!((wav.len(), &wav[..4], &wav[8..16]), (48, &b"RIFF"[..], &b"WAVEfmt "[..]));
        assert_eq!(wav[44..], [255, 63, 1, 128]);
    }
}
