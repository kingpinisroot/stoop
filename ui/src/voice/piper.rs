//! Piper: natural voices that are computed on this computer. What there is, where it is stored and how it is called.
//!
//! The program and each voice only come here after a click. Nothing of it runs between two texts.

use std::{
    env, fs,
    io::{self, Read},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::mpsc::channel,
    thread,
    time::Duration,
};

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::Command;

use crate::{
    models::{self, Part},
    settings::Language,
};

/// All voices come from exactly this state of the repository. In November 2026 some of them were trained again under the
/// same name, and [`PROGRAM`] crashes with those.
const REVISION: &str = "217ddc79818708b078d0d14a8fae9608b9d77141";

/// The last official release for Linux. GitHub knows no checksum for it, this one is also in the package `piper-tts-bin`
/// of Arch Linux.
const PROGRAM: (&str, u64, &str) = (
    "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz",
    26_460_462,
    "a50cb45f355b7af1f6d758c1b360717877ba0a398cc8cbe6d2a7a3a26e225992",
);

/// The executable inside the pinned, checksum-verified Linux archive.
pub const EXECUTABLE: (u64, &str) = (4_999_768, "12672a94ca6716e5a8f335cfa68bf43bd9a33284960e3f9d16b85090bf7aab6b");

/// Whether [`PROGRAM`] runs on this processor.
pub const IS_AVAILABLE: bool = cfg!(target_arch = "x86_64");

/// How long a program may take to say what it can do. In Python, Piper loads all of its libraries before that.
const PATIENCE: Duration = Duration::from_secs(10);
/// Through these, a program finds the screen or a part of itself that is already running. Without a name, Wayland looks
/// into the folder of the session, so that has to go too.
const SESSION: [&str; 5] = ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"];

/// What Piper does itself if the file of a voice does not say it.
const USUAL_RATE: u32 = 22_050;

#[derive(Debug, PartialEq, Eq)]
pub struct Voice {
    pub id: &'static str,
    pub name: &'static str,
    pub language: Language,
    /// In the repository
    folder: &'static str,
    /// Size and SHA-256
    model: (u64, &'static str),
    config: (u64, &'static str),
}

/// Women's voices. The first one of each language is the default.
pub const VOICES: [Voice; 6] = [
    Voice {
        id: "de_DE-kerstin-low",
        name: "Kerstin",
        language: Language::De,
        folder: "de/de_DE/kerstin/low",
        model: (63_104_526, "d352a7641892cebf2903859af94e9ba81a141110215fe3943bcda7f7da401b7a"),
        config: (4158, "56e708556b7b9b7a53c4f8957e021421e69f11a600962bba554cffbe72cf2d47"),
    },
    Voice {
        id: "de_DE-ramona-low",
        name: "Ramona",
        language: Language::De,
        folder: "de/de_DE/ramona/low",
        model: (63_104_526, "a1068592532aad8c49bf3d1a01b8749c11d7dba726689ee28ad64e7b627ae4c5"),
        config: (4157, "64906ab7a050ac685fa3dcea044baa798f67ed77be164f9c668a69298c6487d2"),
    },
    Voice {
        id: "de_DE-eva_k-x_low",
        name: "Eva",
        language: Language::De,
        folder: "de/de_DE/eva_k/x_low",
        model: (20_628_813, "e88cf290fbfb768bf111330d2e8a46e376b0d85e3423a28bfebbc863a260dad8"),
        config: (4158, "ef14b3dcb279ab4b18422a7a132877bee7a148821bd91152fb7ae9c4b3d79625"),
    },
    Voice {
        id: "en_US-amy-medium",
        name: "Amy",
        language: Language::En,
        folder: "en/en_US/amy/medium",
        model: (63_201_294, "b3a6e47b57b8c7fbe6a0ce2518161a50f59a9cdd8a50835c02cb02bdd6206c18"),
        config: (4882, "95a23eb4d42909d38df73bb9ac7f45f597dbfcde2d1bf9526fdeaf5466977d77"),
    },
    Voice {
        id: "en_US-kristin-medium",
        name: "Kristin",
        language: Language::En,
        folder: "en/en_US/kristin/medium",
        model: (63_531_379, "5849957f929cbf720c258f8458692d6103fff2f0e3d3b19c8259474bb06a18d4"),
        config: (4968, "5681426d4aead22195de70531eeeeddb46493cfaffc5764b2ea3db73428b651c"),
    },
    Voice {
        id: "en_GB-alba-medium",
        name: "Alba",
        language: Language::En,
        folder: "en/en_GB/alba/medium",
        model: (63_201_294, "401369c4a81d09fdd86c32c5c864440811dbdcc66466cde2d64f7133a66ad03b"),
        config: (4888, "aa965a2f02ecced632c2694e1fc72bbff6d65f265fab567ca945918c73dd89f4"),
    },
];

impl Voice {
    pub fn bytes(&self) -> u64 {
        self.model.0 + self.config.0
    }
}

/// Where Piper and its voices are
#[derive(Clone, Debug)]
pub struct Piper {
    /// The one you installed yourself
    program: Option<PathBuf>,
    /// The folder `piper` with the downloaded program
    home: PathBuf,
    models: PathBuf,
}

impl Piper {
    /// Everything except a program that is only called `piper`, see [`in_path`].
    pub fn known() -> Self {
        let models = models::directory();
        // `STOOP_MODELS` keeps everything in one place.
        let above = if env::var_os("STOOP_MODELS").is_some() { Some(models.as_path()) } else { models.parent() };
        let home = above.unwrap_or(&models).join("piper");
        let named = env::var_os("STOOP_PIPER_BIN").filter(|path| !path.is_empty()).map(PathBuf::from);
        Self { program: named.or_else(|| super::speak::program("piper-tts")), home, models }
    }

    /// Whether you installed one yourself.
    pub fn has_own(&self) -> bool {
        self.program.is_some()
    }

    pub fn find_own(&mut self) {
        self.program = in_path();
    }

    pub fn adopt(&mut self, program: PathBuf) {
        self.program = Some(program);
    }

    /// Everything below this folder, and only there
    #[cfg(test)]
    pub fn below(folder: &Path, program: Option<PathBuf>) -> Self {
        Self { program, home: folder.join("piper"), models: folder.join("models") }
    }

    fn program(&self) -> Option<PathBuf> {
        self.program.iter().chain([&self.home.join("piper")]).find(|program| program.is_file()).cloned()
    }

    pub fn has_program(&self) -> bool {
        self.program().is_some()
    }

    fn files(&self, voice: &Voice) -> [PathBuf; 2] {
        ["onnx", "onnx.json"].map(|extension| self.models.join(format!("{}.{extension}", voice.id)))
    }

    /// Whether this voice can speak right away.
    pub fn is_ready(&self, voice: &Voice) -> bool {
        self.has_program() && self.files(voice).iter().all(|file| file.is_file())
    }

    pub fn parts(&self, voice: &Voice) -> [Part; 2] {
        let [model, config] = self.files(voice);
        let part = |extension, path, (bytes, sha256): (u64, &str)| Part {
            name: voice.name,
            url: format!("https://huggingface.co/rhasspy/piper-voices/resolve/{REVISION}/{}/{}.{extension}", voice.folder, voice.id),
            path,
            bytes,
            sha256: sha256.into(),
            allow_link: false,
            is_archive: false,
        };
        [part("onnx.json", config, voice.config), part("onnx", model, voice.model)]
    }

    pub fn runtime(&self) -> Part {
        let (url, bytes, sha256) = PROGRAM;
        Part { name: "Piper", url: url.into(), path: self.home.clone(), bytes, sha256: sha256.into(), allow_link: false, is_archive: true }
    }

    /// What has to be downloaded before this voice can speak, the small files first.
    pub fn missing(&self, voice: &Voice) -> Vec<Part> {
        let program = (!self.has_program()).then(|| self.runtime());
        program.into_iter().chain(self.parts(voice).into_iter().filter(|part| !part.path.is_file())).collect()
    }

    /// Deletes the files of this voice, also those of an interrupted download.
    pub fn remove(&self, voice: &Voice) -> Result<(), String> {
        for file in self.files(voice) {
            for file in [file.with_extension("part"), file] {
                match fs::remove_file(&file) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(format!("{} could not be removed: {e}", voice.name));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Reads a text from stdin and writes 16-bit mono sound to stdout, with this many values per second.
    pub fn command(&self, voice: &Voice) -> Option<(Command, u32)> {
        let [model, config] = self.files(voice);
        let mut command = Command::new(self.program()?);
        command.arg("--model").arg(model).arg("--config").arg(&config).arg("--output_raw");
        let about: Option<serde_json::Value> = fs::read(config).ok().and_then(|data| serde_json::from_slice(&data).ok());
        let rate = about.and_then(|about| about["audio"]["sample_rate"].as_u64()).and_then(|rate| rate.try_into().ok());
        Some((command, rate.unwrap_or(USUAL_RATE)))
    }
}

/// The program `piper` from the PATH, if it is the one that speaks. This may take [`PATIENCE`].
///
/// `piper` is also the name of a GNOME tool for gaming mice, a Python script with GTK. That one does not even start.
pub fn in_path() -> Option<PathBuf> {
    super::speak::program("piper").filter(|path| !is_mouse_tool(path) && speaks(path, PATIENCE))
}

/// Whether the help of this program lists what [`Piper::command`] needs. It cannot open a window and gets no input, and
/// nothing of it is left afterwards.
fn speaks(path: &Path, patience: Duration) -> bool {
    let ask = || -> io::Result<String> {
        let (reader, writer) = io::pipe()?;
        let mut command = std::process::Command::new(path);
        command.arg("--help").stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer).process_group(0);
        for name in SESSION {
            command.env_remove(name);
        }
        let mut child = command.spawn()?;
        // Its ends of the pipe have to be closed here, or the answer never ends.
        drop(command);
        let (sender, answer) = channel();
        thread::spawn(move || {
            let mut text = Vec::new();
            let _ = reader.take(1 << 16).read_to_end(&mut text);
            let _ = sender.send(String::from_utf8_lossy(&text).into_owned());
        });
        let answer = answer.recv_timeout(patience);
        // Also whatever a script has started
        if let Some(group) = Pid::from_raw(child.id().cast_signed()) {
            let _ = kill_process_group(group, Signal::KILL);
        }
        child.wait()?;
        answer.map_err(io::Error::other)
    };
    ask().is_ok_and(|help| {
        let has = |flag: &str| help.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))).any(|word| word == flag);
        has("--model") && has("--config") && has("--output_raw")
    })
}

fn is_mouse_tool(path: &Path) -> bool {
    let mut start = Vec::new();
    let _ = fs::File::open(path).and_then(|file| file.take(4096).read_to_end(&mut start));
    String::from_utf8_lossy(&start).contains("gi.repository")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{env::tests::Folder, voice::speak::tests::mock, voice::words};

    fn is_hex(text: &str, length: usize) -> bool {
        text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    }

    #[test]
    fn every_file_is_pinned_to_one_state_and_its_checksum() {
        assert!(is_hex(REVISION, 40));
        let piper = Piper::below(std::path::Path::new("/dev/null/stoop"), None);
        let mut checksums = Vec::new();
        for voice in &VOICES {
            let parts = piper.missing(voice);
            let [program, config, model] = &parts[..] else { panic!("{parts:?}") };
            assert!(program.is_archive && !config.is_archive && !model.is_archive);
            assert!(program.url.starts_with("https://github.com/rhasspy/piper/releases/download/2023.11.14-2/"));
            for (part, end) in [(config, ".onnx.json"), (model, ".onnx")] {
                assert!(part.url.starts_with(&format!("https://huggingface.co/rhasspy/piper-voices/resolve/{REVISION}/")), "{}", part.url);
                assert!(part.url.ends_with(&format!("/{}{end}", voice.id)) && part.path.ends_with(format!("{}{end}", voice.id)));
                // de_DE-kerstin-low is in de/de_DE/kerstin/low.
                let [locale, name, quality]: [&str; 3] = voice.id.split('-').collect::<Vec<_>>().try_into().unwrap();
                assert!(part.url.contains(&format!("/{}/{locale}/{name}/{quality}/", &locale[..2])), "{}", part.url);
                assert_eq!(voice.language.code(), Some(&locale[..2]));
                checksums.push(part.sha256.clone());
            }
            for part in &parts {
                assert!(!part.url.contains("/main/") && is_hex(&part.sha256, 64) && part.bytes > 1000, "{part:?}");
            }
            assert!(model.bytes > 10_000_000 && config.bytes < 100_000);
            assert_eq!(voice.bytes(), model.bytes + config.bytes);
        }
        // No checksum was copied from another file by mistake.
        checksums.sort();
        checksums.dedup();
        assert_eq!(checksums.len(), 2 * VOICES.len());
        for language in [Language::De, Language::En] {
            assert!(VOICES.iter().filter(|voice| voice.language == language).count() >= 2);
        }
    }

    #[test]
    fn only_what_is_missing_gets_downloaded_and_removed() {
        let folder = Folder::create();
        let (piper, voice, other) = (Piper::below(&folder.0, None), &VOICES[0], &VOICES[1]);
        fs::create_dir_all(&piper.models).unwrap();
        fs::create_dir_all(&piper.home).unwrap();
        for file in piper.files(voice).iter().chain(&piper.files(other)) {
            fs::write(file, "").unwrap();
        }
        // A voice without the program cannot speak.
        assert!(!piper.is_ready(voice) && !piper.has_program());
        assert_eq!(piper.missing(voice).iter().map(|part| part.name).collect::<Vec<_>>(), ["Piper"]);
        mock(&piper.home, "piper", "true");
        assert!(piper.is_ready(voice) && piper.missing(voice).is_empty());
        let unfinished = piper.files(voice)[0].with_extension("part");
        fs::write(&unfinished, "").unwrap();
        assert_eq!(piper.remove(voice), Ok(()));
        assert!(!piper.is_ready(voice) && !unfinished.exists() && piper.is_ready(other));
        assert_eq!(piper.missing(voice).len(), 2);
        // Nothing is there anymore, and that is fine.
        assert_eq!(piper.remove(voice), Ok(()));
    }

    #[test]
    fn the_voice_says_how_fast_its_sound_is() {
        let folder = Folder::create();
        let piper = Piper::below(&folder.0, Some(mock(&folder.0, "own-piper", "true")));
        let config = &piper.files(&VOICES[0])[1];
        fs::create_dir_all(&piper.models).unwrap();
        for (text, rate) in [(r#"{"audio":{"sample_rate":16000,"quality":"low"}}"#, 16_000), ("{}", 22_050), ("no JSON", 22_050)] {
            fs::write(config, text).unwrap();
            let (command, found) = piper.command(&VOICES[0]).unwrap();
            assert_eq!(found, rate, "{text}");
            assert!(command.as_std().get_program().to_str().unwrap().ends_with("own-piper"));
        }
        assert!(Piper::below(&folder.0, None).command(&VOICES[0]).is_none());
    }

    #[test]
    fn a_tool_for_mice_is_no_voice() {
        let folder = Folder::create();
        for (name, start, is_mouse) in [
            ("mouse", "#!/usr/bin/env python3\n\nimport gi\ngi.require_version('Gtk', '3.0')\nfrom gi.repository import Gio, Gtk\n", true),
            ("pip", "#!/usr/bin/python3\nimport sys\nfrom piper_tts.__main__ import main\n", false),
            ("official", "\u{7f}ELF", false),
        ] {
            let path = folder.0.join(name);
            fs::write(&path, start).unwrap();
            assert_eq!(is_mouse_tool(&path), is_mouse, "{name}");
        }
    }

    #[test]
    fn only_a_program_that_speaks_is_piper() {
        let folder = Folder::create();
        // The official one, the one in Python, and a wrapper around either
        let official = "usage: piper [options]\n   -m  FILE  --model FILE  path to onnx model file\n   -c  FILE  --config FILE\n   --output_raw  output raw audio to stdout";
        let python =
            "usage: piper [-h] -m MODEL [-c CONFIG]\n  -m MODEL, --model MODEL\n  -c CONFIG, --config CONFIG\n  --output-raw, --output_raw";
        for (name, script, is_piper) in [
            ("official", format!("[ \"$*\" = --help ] && echo '{official}' >&2"), true),
            ("python", format!("[ \"$*\" = --help ] && echo '{python}'"), true),
            ("wrapper", format!("sh -c \"echo '{python}'\""), true),
            // Whoever imports GTK later on is not recognized by the beginning of the file.
            ("mouse wrapper", "exec python3 -c 'print(\"Usage: piper [--version] [--model]\")'".into(), false),
            ("mouse", "echo 'Configure your gaming mouse'".into(), false),
            ("nearly", format!("echo '{}'", python.replace("--output_raw", "--output_raw_file")), false),
            ("silent", "exit 1".into(), false),
        ] {
            assert_eq!(speaks(&mock(&folder.0, name, &script), PATIENCE), is_piper, "{name}");
        }
        assert!(!speaks(&folder.0.join("gone"), PATIENCE));
    }

    #[test]
    fn a_program_that_does_not_answer_leaves_nothing_behind() {
        let folder = Folder::create();
        // It waits for input that never comes, or starts something else that goes on.
        for script in ["read line; exec sleep 60", "sleep 60 & echo $! > \"$0.pid\"; wait", "sleep 60 & echo $! > \"$0.pid\""] {
            let path = mock(&folder.0, "piper", script);
            let start = std::time::Instant::now();
            assert!(!speaks(&path, Duration::from_millis(300)), "{script}");
            assert!(start.elapsed() < Duration::from_secs(5), "{script}");
            if let Ok(pid) = fs::read_to_string(folder.0.join("piper.pid")) {
                let state = || fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
                let is_over = || state().rsplit(')').next().is_none_or(|rest| rest.is_empty() || rest.starts_with(" Z"));
                assert!(
                    (0..200).any(|_| is_over() || {
                        thread::sleep(Duration::from_millis(5));
                        false
                    }),
                    "{script}: {}",
                    state()
                );
            }
        }
        // Whoever writes without an end does not get to fill the memory either.
        assert!(!speaks(&mock(&folder.0, "yes", "exec yes"), PATIENCE));
    }

    /// With hands-free on, the microphone hears the preview.
    #[test]
    fn a_preview_neither_calls_nor_stops_stoop() {
        use crate::voices::Sample;
        let system = [Language::De, Language::En].map(Sample::System);
        for sample in VOICES.iter().map(Sample::Voice).chain(system) {
            let text = sample.text();
            for part in text.split_inclusive(['.', ',']).chain([text.as_str()]) {
                assert!(!words::is_urgent(part) && !words::is_stop(part) && words::after_name(part).is_none(), "{part}");
            }
            assert_eq!(words::is_german(&text), sample.language() == Language::De, "{text}");
        }
    }

    /// The real files, from the real servers, spoken by the real program: cargo test -p stoop-ui real_voices -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "downloads 360 MB"]
    async fn the_real_voices_speak() {
        use crate::voice::speak::{Plan, Speaker, Speech, tests::PLAYER};
        use std::process::Command;
        let folder = Folder::create();
        let piper = Piper::below(&folder.0, None);
        let speaker = Speaker::with(piper.clone(), None, vec![mock(&folder.0, "pw-play", PLAYER)]);
        for voice in &VOICES {
            let load = |part: Part| (part.clone(), std::thread::spawn(move || part.download_while(|_| true)));
            let threads: Vec<_> = piper.missing(voice).into_iter().map(load).collect();
            for (part, thread) in threads {
                assert_eq!(thread.join().unwrap(), Ok(()));
                assert!(part.is_archive || fs::metadata(&part.path).unwrap().len() == part.bytes, "{part:?}");
            }
            let plan = Plan { language: voice.language, voice: Some(voice) };
            assert_eq!(speaker.clone().say(Speech::default(), crate::voices::Sample::Voice(voice).text(), plan).await, None);
            let (_, rate) = piper.command(voice).unwrap();
            let seconds = fs::metadata(folder.0.join("pw-play.sound")).unwrap().len() as f32 / 2.0 / rate as f32;
            assert!((2.0..12.0).contains(&seconds), "{}: {seconds} s", voice.name);
            println!("{}: {seconds:.1} s at {rate} Hz", voice.name);
            assert!(piper.remove(voice).is_ok() && piper.has_program());
        }
        let left = Command::new("pgrep").args(["-f", folder.0.to_str().unwrap()]).output().unwrap();
        assert!(left.stdout.is_empty());
    }
}
