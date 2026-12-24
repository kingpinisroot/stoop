//! Sprachmodelle: was es gibt, wo es liegt und wie es nach deiner Zustimmung hierher kommt.

use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    time::Duration,
};

use sha2::{Digest, Sha256};

use crate::settings::folder;

#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    file: &'static str,
    repository: &'static str,
    pub bytes: u64,
    sha256: &'static str,
}

/// Das erste Modell ist die Voreinstellung.
pub const MODELS: [Model; 3] = [
    Model {
        id: "parakeet",
        name: "Parakeet",
        file: "parakeet-ultra-Q8_0.gguf",
        repository: "parakeet-ultra-gguf",
        bytes: 740_363_168,
        sha256: "007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59",
    },
    Model {
        id: "whisper-turbo",
        name: "Whisper Turbo",
        file: "whisper-large-v3-turbo-Q5_K_M.gguf",
        repository: "whisper-large-v3-turbo-gguf",
        bytes: 619_628_096,
        sha256: "06fc9923c09fb3ae878ea12c34d1be3ed18fad039ab14b4b045c7b6c40af56b2",
    },
    Model {
        id: "whisper-small",
        name: "Whisper Small",
        file: "whisper-small-Q8_0.gguf",
        repository: "whisper-small-gguf",
        bytes: 269_751_136,
        sha256: "9b9c8811bbcc82a7766f0fb0925614bdacb0923b2cc630daeac17108b655b860",
    },
];

/// Erkennt nur, ob jemand spricht.
pub const VAD: Model = Model {
    id: "vad",
    name: "Silero VAD",
    file: "silero-vad-v6.2-F32.gguf",
    repository: "silero-vad-v6.2-gguf",
    bytes: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

pub fn directory() -> PathBuf {
    env::var_os("STOOP_MODELS").map_or_else(|| folder("XDG_DATA_HOME", ".local/share").join("models"), PathBuf::from)
}

impl Model {
    pub fn path(&self) -> PathBuf {
        directory().join(self.file)
    }

    pub fn exists(&self) -> bool {
        self.path().exists()
    }

    /// Lädt die Datei und meldet unterwegs die Zahl der Bytes. Ein abgebrochener Download geht dort weiter, wo er war.
    /// Erst nach bestandener Prüfsumme bekommt sie ihren Namen. Gibt `progress` falsch zurück, bricht der Download ab.
    pub fn download(&self, mut progress: impl FnMut(u64) -> bool) -> Result<(), String> {
        let text = |e: &dyn std::fmt::Display| format!("{} could not be downloaded: {e}", self.name);
        fs::create_dir_all(directory()).map_err(|e| text(&e))?;
        let part = self.path().with_extension("part");
        let have = fs::metadata(&part).map_or(0, |meta| meta.len());
        let url = format!("https://huggingface.co/handy-computer/{}/resolve/main/{}", self.repository, self.file);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent("stoop-ui")
            .timeout_connect(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .into();
        let mut request = agent.get(&url);
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let mut response = request.call().map_err(|e| text(&e))?;
        let status = response.status().as_u16();
        // 416: Die Datei war schon vollständig, es fehlt nur noch die Prüfung.
        if status != 416 {
            if !(200..300).contains(&status) {
                return Err(text(&format!("HTTP {status}")));
            }
            let mut done = if status == 206 { have } else { 0 };
            let mut options = fs::OpenOptions::new();
            options.create(true).write(true).append(done > 0).truncate(done == 0);
            let mut file = options.open(&part).map_err(|e| text(&e))?;
            let mut source = response.body_mut().with_config().limit(u64::MAX).reader();
            let mut buffer = vec![0; 1 << 20];
            loop {
                let count = source.read(&mut buffer).map_err(|e| text(&e))?;
                if count == 0 {
                    break;
                }
                // Erst fragen, dann schreiben: Nach einem Abbruch gehört die Datei vielleicht schon dem nächsten Versuch.
                if !progress(done) {
                    return Err("The download is paused".into());
                }
                file.write_all(&buffer[..count]).map_err(|e| text(&e))?;
                done += count as u64;
            }
        }
        let mut hash = Sha256::new();
        io::copy(&mut fs::File::open(&part).map_err(|e| text(&e))?, &mut hash).map_err(|e| text(&e))?;
        let hash: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        if hash != self.sha256 {
            let _ = fs::remove_file(&part);
            return Err(text(&"the file is damaged, please try again"));
        }
        fs::rename(&part, self.path()).map_err(|e| text(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// STOOP_MODELS=$(mktemp -d) cargo test -p stoop-ui -- --ignored
    #[test]
    #[ignore = "downloads 1 MB and needs STOOP_MODELS"]
    fn downloads_resumes_and_checks() {
        assert!(env::var_os("STOOP_MODELS").is_some() && !VAD.exists());
        let part = VAD.path().with_extension("part");
        assert_eq!(VAD.download(|done| done == 0), Err("The download is paused".into()));
        let paused = fs::metadata(&part).unwrap().len();
        let mut first = None;
        VAD.download(|done| *first.get_or_insert(done) == paused).unwrap();
        assert!(0 < paused && paused < VAD.bytes && VAD.exists() && !part.exists());
        // Eine beschädigte Datei bekommt nie ihren Namen.
        fs::remove_file(VAD.path()).unwrap();
        fs::write(&part, vec![0; VAD.bytes as usize]).unwrap();
        assert!(VAD.download(|_| true).unwrap_err().contains("damaged"));
        assert!(!VAD.exists() && !part.exists());
    }
}
