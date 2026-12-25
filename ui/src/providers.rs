//! The tab for model providers: what you type there, and what of it is in `~/.config/stoop/.env`.
//!
//! A saved key never comes back into a field. The window only knows that there is one.

use std::{fmt, path::PathBuf};

use crate::{agent, env};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    #[default]
    DeepSeek,
    Gemini,
    /// Any server with an OpenAI-compatible API
    Custom,
}

const PROVIDER: &str = "STOOP_PROVIDER";

impl Provider {
    pub const ALL: [Self; 3] = [Self::DeepSeek, Self::Gemini, Self::Custom];

    pub fn name(self) -> &'static str {
        ["DeepSeek", "Gemini", "Custom"][self as usize]
    }

    /// The value of `STOOP_PROVIDER`
    fn id(self) -> &'static str {
        ["deepseek", "gemini", "custom"][self as usize]
    }

    /// The key it cannot work without
    fn key(self) -> Option<Field> {
        [Some(Field::DeepSeek), Some(Field::Gemini), None][self as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    DeepSeek,
    Gemini,
    Url,
    Model,
    /// The key of the custom provider
    Key,
}

impl Field {
    const ALL: [Self; 5] = [Self::DeepSeek, Self::Gemini, Self::Url, Self::Model, Self::Key];

    fn variable(self) -> &'static str {
        ["DEEPSEEK_API_KEY", "GEMINI_API_KEY", "STOOP_CUSTOM_URL", "STOOP_CUSTOM_MODEL", "STOOP_CUSTOM_KEY"][self as usize]
    }

    pub fn is_secret(self) -> bool {
        !matches!(self, Self::Url | Self::Model)
    }
}

/// What is typed into a field. It never shows up in a log.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Typed(pub String);

impl fmt::Debug for Typed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Typed(…)")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Key {
    #[default]
    Missing,
    Saved,
    /// Not in the file, but the agent finds it in its environment
    Inherited,
}

#[derive(Debug)]
pub struct Providers {
    file: PathBuf,
    /// From the file, without looking at Turbo
    pub configured: Provider,
    /// Selected in the tab, applies once it is saved
    pub chosen: Provider,
    typed: [Typed; Field::ALL.len()],
    keys: [Key; Field::ALL.len()],
    /// What came of the last click
    pub feedback: Option<Result<String, String>>,
}

impl Providers {
    pub fn new(file: PathBuf) -> Self {
        let mut new = Self {
            file,
            configured: Provider::default(),
            chosen: Provider::default(),
            typed: Default::default(),
            keys: Default::default(),
            feedback: None,
        };
        new.reload(false);
        new
    }

    /// Reads the file again, because you may have changed it by hand. What was typed and not saved is gone.
    pub fn reload(&mut self, turbo: bool) {
        self.typed = Default::default();
        self.feedback = None;
        self.look();
        self.chosen = if turbo { Provider::Gemini } else { self.configured };
        let text = env::read(&self.file).unwrap_or_default();
        for field in [Field::Url, Field::Model] {
            self.typed[field as usize] = Typed(env::value(&text, field.variable()).unwrap_or_default());
        }
    }

    /// Looks up what is saved, and leaves what is typed alone.
    fn look(&mut self) {
        let text = env::read(&self.file).unwrap_or_default();
        let saved = |name: &str| env::value(&text, name).filter(|value| !value.is_empty());
        self.keys = Field::ALL.map(|field| match saved(field.variable()) {
            Some(_) => Key::Saved,
            None if agent::inherited(field.variable()).is_some() => Key::Inherited,
            None => Key::Missing,
        });
        let configured = saved(PROVIDER).or_else(|| agent::inherited(PROVIDER)).unwrap_or_default();
        self.configured = Provider::ALL.into_iter().find(|provider| provider.id() == configured).unwrap_or_default();
    }

    pub fn key(&self, field: Field) -> Key {
        self.keys[field as usize]
    }

    pub fn typed(&self, field: Field) -> &str {
        &self.typed[field as usize].0
    }

    pub fn edit(&mut self, field: Field, typed: Typed) {
        self.typed[field as usize] = typed;
        self.feedback = None;
    }

    pub fn choose(&mut self, provider: Provider) {
        self.chosen = provider;
        self.feedback = None;
    }

    /// Returns whether it is in the file now.
    pub fn save(&mut self) -> bool {
        let text = |field| self.typed(field).trim();
        let is_custom = self.chosen == Provider::Custom;
        let problem = match (text(Field::Url), text(Field::Model)) {
            ("", _) if is_custom => Some("Custom needs a base URL."),
            (url, _) if !url.is_empty() && !is_base_url(url) => Some("The base URL must look like http://localhost:11434/v1."),
            (_, "") if is_custom => Some("Custom needs the name of a model."),
            _ => None,
        };
        if let Some(problem) = problem {
            self.feedback = Some(Err(problem.into()));
            return false;
        }
        let mut changes = vec![(PROVIDER, Some(self.chosen.id()))];
        for field in Field::ALL {
            match text(field) {
                // An empty field says nothing about a saved key. There is a button to remove it.
                "" if field.is_secret() => {}
                "" => changes.push((field.variable(), None)),
                text => changes.push((field.variable(), Some(text))),
            }
        }
        if let Err(why) = env::update(&self.file, &changes) {
            self.feedback = Some(Err(why));
            return false;
        }
        for field in Field::ALL.into_iter().filter(|field| field.is_secret()) {
            self.typed[field as usize] = Typed::default();
        }
        self.look();
        self.feedback = Some(Ok(match self.chosen.key().map(|field| self.key(field)) {
            Some(Key::Missing) => format!("Saved. {} still needs an API key.", self.chosen.name()),
            _ => "Saved. It applies from the next task on.".into(),
        }));
        true
    }

    /// Removes a key from the file.
    pub fn clear(&mut self, field: Field) {
        let done = env::update(&self.file, &[(field.variable(), None)]);
        self.look();
        self.feedback = Some(done.map(|()| match self.key(field) {
            Key::Inherited => "Key removed. Another one from the environment still applies.".into(),
            _ => "Key removed.".into(),
        }));
    }

    /// Without Turbo, Gemini would still answer if it is also the configured provider.
    pub fn leave_gemini(&mut self) -> Result<(), String> {
        if self.configured == Provider::Gemini {
            env::update(&self.file, &[(PROVIDER, Some(Provider::DeepSeek.id()))])?;
            self.look();
        }
        Ok(())
    }
}

/// The agent checks the same in custom.ts.
fn is_base_url(url: &str) -> bool {
    let rest = url.split_once("://").filter(|(scheme, _)| ["http", "https"].iter().any(|known| scheme.eq_ignore_ascii_case(known)));
    let Some((_, rest)) = rest else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.ends_with(']') => (name, Some(port)),
        _ => (host, None),
    };
    !name.is_empty()
        && port.is_none_or(|port| port.parse::<u16>().is_ok())
        && !rest.contains(|c: char| c.is_whitespace() || "?#\\".contains(c))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::env::tests::Folder;

    fn providers(text: &str) -> (Providers, Folder) {
        let folder = Folder::create();
        fs::create_dir(folder.0.join("stoop")).unwrap();
        fs::write(folder.file(), text).unwrap();
        (Providers::new(folder.file()), folder)
    }

    fn edit(providers: &mut Providers, field: Field, text: &str) {
        providers.edit(field, Typed(text.into()));
    }

    #[test]
    fn a_saved_key_never_comes_back_into_the_window() {
        let (mut form, folder) = providers("DEEPSEEK_API_KEY=sk-old\nSTOOP_CUSTOM_KEY=k\nSTOOP_CUSTOM_MODEL=llama\n");
        assert_eq!([Field::DeepSeek, Field::Gemini, Field::Key].map(|field| form.key(field)), [Key::Saved, Key::Missing, Key::Saved]);
        assert_eq!([Field::DeepSeek, Field::Key, Field::Model].map(|field| form.typed(field)), ["", "", "llama"]);
        edit(&mut form, Field::Gemini, "AIza-new");
        assert!(!format!("{form:?}").contains("AIza"));
        assert!(form.save());
        assert_eq!((form.key(Field::Gemini), form.typed(Field::Gemini)), (Key::Saved, ""));
        // The other keys were not touched, although their fields are empty.
        let text = fs::read_to_string(folder.file()).unwrap();
        assert_eq!(
            text,
            "DEEPSEEK_API_KEY=sk-old\nSTOOP_CUSTOM_KEY=k\nSTOOP_CUSTOM_MODEL=llama\nSTOOP_PROVIDER=deepseek\nGEMINI_API_KEY=AIza-new\n"
        );
        assert!(!format!("{form:?}").contains("sk-old"));
    }

    #[test]
    fn clearing_removes_the_line_and_nothing_else() {
        let (mut form, folder) = providers("# mine\nGROQ_API_KEY=g\nDEEPSEEK_API_KEY=sk\nSTOOP_RPM=0\n");
        edit(&mut form, Field::Gemini, "typed");
        form.clear(Field::DeepSeek);
        assert_eq!(fs::read_to_string(folder.file()).unwrap(), "# mine\nGROQ_API_KEY=g\nSTOOP_RPM=0\n");
        assert_eq!((form.key(Field::DeepSeek), form.typed(Field::Gemini)), (Key::Missing, "typed"));
        assert!(form.feedback.as_ref().unwrap().is_ok());
        form.reload(false);
        assert_eq!(form.typed(Field::Gemini), "");
    }

    #[test]
    fn custom_needs_an_address_and_a_model_but_no_key() {
        let (mut form, folder) = providers("");
        form.choose(Provider::Custom);
        for (url, model) in [("", "llama"), ("localhost:11434", "llama"), ("http://", "llama"), ("http://localhost:11434/v1", " ")] {
            edit(&mut form, Field::Url, url);
            edit(&mut form, Field::Model, model);
            assert!(!form.save() && form.feedback.as_ref().unwrap().is_err(), "{url} {model}");
            assert_eq!(fs::read_to_string(folder.file()).unwrap(), "");
        }
        edit(&mut form, Field::Model, "llama 3");
        assert!(form.save());
        let text = fs::read_to_string(folder.file()).unwrap();
        assert_eq!(text, "STOOP_PROVIDER=custom\nSTOOP_CUSTOM_URL=http://localhost:11434/v1\nSTOOP_CUSTOM_MODEL='llama 3'\n");
        assert_eq!((form.configured, form.key(Field::Key)), (Provider::Custom, Key::Missing));
        // An empty address goes away, as soon as nobody needs it.
        form.choose(Provider::Gemini);
        edit(&mut form, Field::Url, "");
        assert!(form.save() && form.feedback.as_ref().unwrap().as_ref().unwrap().contains("Gemini still needs"));
        assert_eq!(fs::read_to_string(folder.file()).unwrap(), "STOOP_PROVIDER=gemini\nSTOOP_CUSTOM_MODEL='llama 3'\n");
    }

    #[test]
    fn knows_a_base_url() {
        for good in
            ["http://localhost:11434/v1", "https://example.com", "HTTPS://example.com/v1/", "http://[::1]:8000/v1", "http://[::1]/v1"]
        {
            assert!(is_base_url(good), "{good}");
        }
        for bad in [
            "",
            "localhost:1/v1",
            "ftp://x",
            "http://",
            "http:///v1",
            "http://:80",
            "http://a b",
            "https://x/v1?key=1",
            "http://x:port",
            "http://x:99999",
        ] {
            assert!(!is_base_url(bad), "{bad}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_written_is_reported() {
        let folder = Folder::create();
        fs::write(folder.0.join("stoop"), "a file where the folder should be").unwrap();
        let mut form = Providers::new(folder.file());
        edit(&mut form, Field::DeepSeek, "sk-new");
        assert!(!form.save());
        let why = form.feedback.clone().unwrap().unwrap_err();
        assert!(why.contains("not saved") && !why.contains("sk-new"), "{why}");
        // What was typed is still there for another try.
        assert_eq!(form.typed(Field::DeepSeek), "sk-new");
    }
}
