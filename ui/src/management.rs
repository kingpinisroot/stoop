//! The local model inventory and its one cancellable operation. Drawing only reads cached state.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::{
    models::{MODELS, Model, Part, Snapshot, State, VAD},
    voice::piper::{Piper, VOICES, Voice},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Speech(&'static Model),
    Voice(&'static Voice),
    Runtime,
}

impl Item {
    pub fn name(self) -> &'static str {
        match self {
            Self::Speech(model) => model.name,
            Self::Voice(voice) => voice.name,
            Self::Runtime => "Piper runtime",
        }
    }

    fn parts(self, piper: &Piper) -> Vec<Part> {
        match self {
            Self::Speech(model) => vec![model.part()],
            Self::Voice(voice) => piper.parts(voice).into(),
            Self::Runtime => vec![piper.runtime()],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Verify,
    Repair,
    Download,
    Remove,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub item: Item,
    pub state: State,
    pub bytes: u64,
    stamps: Vec<Snapshot>,
}

impl Entry {
    pub(crate) fn inspect(item: Item, parts: &[Part]) -> Self {
        let (states, stamps): (Vec<_>, Vec<_>) = parts.iter().map(Part::inspect).unzip();
        let state = if states.contains(&State::Corrupted) {
            State::Corrupted
        } else if states.iter().all(|s| *s == State::Installed) {
            State::Installed
        } else if states.iter().all(|s| *s == State::NotInstalled) {
            State::NotInstalled
        } else {
            State::Partial
        };
        Self { item, state, bytes: parts.iter().map(|p| p.bytes).sum(), stamps }
    }

    pub fn linked(&self) -> bool {
        self.stamps.iter().any(|stamp| stamp.linked)
    }

    pub fn allows(&self, action: Action) -> bool {
        if self.linked() && action != Action::Verify {
            return false;
        }
        match action {
            Action::Verify => matches!(self.state, State::Installed | State::Verified),
            Action::Repair => matches!(self.state, State::Partial | State::Corrupted),
            Action::Download => matches!(self.state, State::NotInstalled | State::Partial),
            Action::Remove => self.state != State::NotInstalled,
        }
    }
}

#[derive(Debug)]
pub struct Work {
    pub id: u64,
    pub item: Item,
    pub action: Action,
    go_on: Arc<AtomicBool>,
    pub ended: Option<Result<Entry, String>>,
}

impl Drop for Work {
    fn drop(&mut self) {
        self.go_on.store(false, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Management {
    pub open: bool,
    pub entries: Vec<Entry>,
    pub work: Option<Work>,
    serial: u64,
}

impl Management {
    pub fn refresh(&mut self, piper: &Piper) {
        let items = MODELS
            .iter()
            .chain([&VAD])
            .map(Item::Speech)
            .chain([Item::Runtime])
            .chain(VOICES.iter().map(Item::Voice))
            .map(|item| (item, item.parts(piper)));
        self.refresh_items(items);
    }

    fn refresh_items(&mut self, items: impl IntoIterator<Item = (Item, Vec<Part>)>) {
        self.entries = items
            .into_iter()
            .map(|(item, parts)| {
                let mut entry = Entry::inspect(item, &parts);
                if entry.state == State::Installed
                    && let Some(previous) = self.entries.iter().find(|old| old.item == item && old.stamps == entry.stamps)
                {
                    entry.state = previous.state;
                }
                entry
            })
            .collect();
    }

    pub fn begin(
        &mut self,
        item: Item,
        action: Action,
        piper: &Piper,
    ) -> Option<impl FnOnce() -> Result<Entry, String> + Send + 'static + use<>> {
        if !self.open || self.work.is_some() {
            return None;
        }
        let entry = self.entries.iter().find(|e| e.item == item && e.allows(action))?.clone();
        let parts = item.parts(piper);
        let go_on = Arc::new(AtomicBool::new(true));
        self.serial += 1;
        self.work = Some(Work { id: self.serial, item, action, go_on: go_on.clone(), ended: None });
        Some(move || perform(&entry, action, &parts, &go_on))
    }
}

fn perform(expected: &Entry, action: Action, parts: &[Part], go_on: &AtomicBool) -> Result<Entry, String> {
    let item = expected.item;
    let before = Entry::inspect(item, parts);
    let repair_digest = action == Action::Repair && expected.state == State::Corrupted && !before.linked();
    if before.stamps != expected.stamps || !(before.allows(action) || repair_digest) {
        return Err("The files changed. Check the model list again.".into());
    }
    let mut verified = true;
    for part in parts {
        if !go_on.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        match action {
            Action::Remove => part.remove(go_on).map_err(|e| e.to_string())?,
            Action::Verify => verified &= part.verify(go_on).map_err(|e| e.to_string())? == State::Verified,
            Action::Repair => part.repair(go_on, |_| {})?,
            Action::Download if part.inspect().0 == State::Installed => {
                verified &= part.verify(go_on).map_err(|e| e.to_string())? == State::Verified;
            }
            Action::Download => part.download(go_on, |_| {})?,
        }
    }
    let mut entry = Entry::inspect(item, parts);
    if action == Action::Verify && before.stamps != entry.stamps {
        return Err("The files changed during verification.".into());
    }
    if entry.state == State::Installed {
        entry.state = if verified { State::Verified } else { State::Corrupted };
    }
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{
        env::tests::Folder,
        models::tests::{Server, speech_model},
    };

    #[test]
    fn linked_speech_models_allow_only_read_only_verification_even_after_a_bad_digest() {
        let folder = Folder::create();
        let model = speech_model(&folder);
        let item = Item::Speech(model);
        let parts = [model.part()];
        let target = folder.0.join("external");
        fs::write(&target, b"good").unwrap();
        fs::hard_link(&target, folder.0.join("shared")).unwrap();
        std::os::unix::fs::symlink(&target, model.path()).unwrap();
        let go_on = AtomicBool::new(true);
        let check = |entry: &Entry| {
            assert!(entry.linked());
            for action in [Action::Download, Action::Repair, Action::Remove] {
                assert!(!entry.allows(action));
                assert!(perform(entry, action, &parts, &go_on).is_err());
            }
        };
        let installed = Entry::inspect(item, &parts);
        check(&installed);
        assert!(installed.allows(Action::Verify));
        let verified = perform(&installed, Action::Verify, &parts, &go_on).unwrap();
        check(&verified);
        assert_eq!(verified.state, State::Verified);
        let replacement = folder.0.join("replacement");
        std::os::unix::fs::symlink(folder.0.join("shared"), &replacement).unwrap();
        fs::rename(replacement, model.path()).unwrap();
        assert!(perform(&verified, Action::Verify, &parts, &go_on).is_err());
        fs::write(&target, b"oops").unwrap();
        let corrupt = perform(&Entry::inspect(item, &parts), Action::Verify, &parts, &go_on).unwrap();
        check(&corrupt);
        assert_eq!(corrupt.state, State::Corrupted);
        fs::write(&target, b"short").unwrap();
        let wrong_size = Entry::inspect(item, &parts);
        check(&wrong_size);
        assert_eq!(wrong_size.state, State::Corrupted);
        fs::remove_file(target).unwrap();
        check(&Entry::inspect(item, &parts));
    }

    #[test]
    fn refresh_drops_cached_verification_across_link_and_file_swaps() {
        let folder = Folder::create();
        let model = speech_model(&folder);
        let item = Item::Speech(model);
        let parts = vec![model.part()];
        let good = folder.0.join("good");
        let shared = folder.0.join("shared");
        let evil = folder.0.join("evil");
        fs::write(&good, b"good").unwrap();
        fs::hard_link(&good, &shared).unwrap();
        fs::write(&evil, b"evil").unwrap();

        let go_on = AtomicBool::new(true);
        let mut management = Management::default();
        let refresh = |management: &mut Management| -> Entry {
            management.refresh_items([(item, parts.clone())]);
            management.entries[0].clone()
        };
        let verify = |management: &mut Management| -> Entry {
            let current = refresh(management);
            let verified = perform(&current, Action::Verify, &parts, &go_on).unwrap();
            assert_eq!(verified.state, State::Verified);
            management.entries[0] = verified.clone();
            // Without any file or link swap, refresh preserves the cached verification.
            let kept = refresh(management);
            assert_eq!(kept.state, State::Verified);
            kept
        };

        // 1. Atomic swap of symlink to another file of the same size invalidates Verified.
        std::os::unix::fs::symlink(&good, model.path()).unwrap();
        assert!(verify(&mut management).linked());
        let tmp = folder.0.join("tmp-link");
        std::os::unix::fs::symlink(&evil, &tmp).unwrap();
        fs::rename(&tmp, model.path()).unwrap();
        let swapped = refresh(&mut management);
        assert_eq!(swapped.state, State::Installed);
        assert!(swapped.linked());

        // 2. Unlink + recreate symlink to another file of the same size invalidates Verified.
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&good, model.path()).unwrap();
        verify(&mut management);
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&evil, model.path()).unwrap();
        let swapped = refresh(&mut management);
        assert_eq!(swapped.state, State::Installed);
        assert!(swapped.linked());

        // 3. Swapping symlink target path even to a hard link of the same inode invalidates Verified.
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&good, model.path()).unwrap();
        verify(&mut management);
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&shared, model.path()).unwrap();
        let swapped = refresh(&mut management);
        assert_eq!(swapped.state, State::Installed);
        assert!(swapped.linked());

        // 4. Repointing an intermediate symlink to a same-size file invalidates Verified.
        let mid = folder.0.join("mid");
        std::os::unix::fs::symlink(&good, &mid).unwrap();
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&mid, model.path()).unwrap();
        verify(&mut management);
        std::os::unix::fs::symlink(&evil, &tmp).unwrap();
        fs::rename(&tmp, &mid).unwrap();
        let swapped = refresh(&mut management);
        assert_eq!(swapped.state, State::Installed);
        assert!(swapped.linked());

        // 5. Replacing a symlink with a direct hard link to the same inode invalidates Verified.
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&good, model.path()).unwrap();
        verify(&mut management);
        fs::remove_file(model.path()).unwrap();
        fs::hard_link(&good, model.path()).unwrap();
        let hard = refresh(&mut management);
        assert_eq!(hard.state, State::Installed);
        assert!(hard.linked());
        assert!(hard.allows(Action::Verify) && !hard.allows(Action::Repair) && !hard.allows(Action::Remove));

        // 6. Verifying a direct hard link, then unlinking the other names turns it into an unverified regular file.
        assert!(verify(&mut management).linked());
        fs::remove_file(&good).unwrap();
        fs::remove_file(&shared).unwrap();
        let owned = refresh(&mut management);
        assert_eq!(owned.state, State::Installed);
        assert!(!owned.linked());

        // 7. Verifying a regular file, then hard-linking it marks it linked and invalidates Verified.
        assert!(!verify(&mut management).linked());
        fs::hard_link(model.path(), &good).unwrap();
        let relinked = refresh(&mut management);
        assert_eq!(relinked.state, State::Installed);
        assert!(relinked.linked());

        // 8. Replacing a verified symlink by moving the exact same target file into place invalidates Verified.
        fs::remove_file(model.path()).unwrap();
        std::os::unix::fs::symlink(&good, model.path()).unwrap();
        assert!(verify(&mut management).linked());
        fs::rename(&good, model.path()).unwrap();
        let moved = refresh(&mut management);
        assert_eq!(moved.state, State::Installed);
        assert!(!moved.linked());

        // 9. Moving a verified regular file out and replacing it with a symlink to the same inode invalidates Verified.
        assert!(!verify(&mut management).linked());
        fs::rename(model.path(), &good).unwrap();
        std::os::unix::fs::symlink(&good, model.path()).unwrap();
        let back_to_link = refresh(&mut management);
        assert_eq!(back_to_link.state, State::Installed);
        assert!(back_to_link.linked());
    }

    #[test]
    fn both_files_of_a_voice_must_pass_and_a_bad_digest_can_be_repaired() {
        let folder = Folder::create();
        let piper = Piper::below(&folder.0, None);
        let voice = &VOICES[0];
        let item = Item::Voice(voice);
        let server = Server::start(vec![("config", b"{}".to_vec()), ("model", b"good".to_vec())]);
        let [config, model] = piper.parts(voice);
        let parts = [server.serve(config, "config", b"{}"), server.serve(model, "model", b"good")];
        let go_on = AtomicBool::new(true);
        let run = |entry: &Entry, action| perform(entry, action, &parts, &go_on).unwrap();
        let empty = Entry::inspect(item, &parts);
        assert_eq!(empty.state, State::NotInstalled);
        let downloaded = run(&empty, Action::Download);
        assert_eq!(downloaded.state, State::Verified);
        server.asked();
        assert_eq!(run(&downloaded, Action::Verify).state, State::Verified);
        fs::write(&parts[1].path, "goof").unwrap();
        let corrupt = run(&Entry::inspect(item, &parts), Action::Verify);
        assert_eq!(corrupt.state, State::Corrupted);
        assert!(server.asked().is_empty());
        fs::write(parts[1].path.with_extension("part"), "bad").unwrap();
        let repaired = run(&corrupt, Action::Repair);
        assert_eq!(repaired.state, State::Verified);
        assert_eq!(server.asked(), [("config".into(), 0), ("model".into(), 0)]);
        assert_eq!(run(&repaired, Action::Verify).state, State::Verified);
        fs::remove_file(&parts[0].path).unwrap();
        let partial = Entry::inspect(item, &parts);
        assert_eq!(partial.state, State::Partial);
        assert_eq!(run(&partial, Action::Remove).state, State::NotInstalled);
    }
}
