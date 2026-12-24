//! Text einfügen über das Clipboard-Portal: alten Inhalt sichern, Text anbieten, Einfügen auslösen,
//! alten Inhalt zurückgeben. Kein Hilfsfenster nötig, anders als bei `wl-copy` unter GNOME.

use std::{
    io,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

use ashpd::{
    desktop::{
        Session,
        clipboard::{Clipboard as Portal, RequestClipboardOptions, SelectionOwnerChanged, SetSelectionOptions},
        remote_desktop::RemoteDesktop,
    },
    zbus::OwnedObjectPath,
};
use futures_util::StreamExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe,
    sync::{Mutex as Turn, MutexGuard, oneshot, watch},
    task::AbortHandle,
    time::{Instant, sleep_until, timeout, timeout_at},
};

use crate::{input::Input, log};

const TEXT: &str = "text/plain;charset=utf-8";
const TEXT_ALIASES: [&str; 5] = [TEXT, "UTF8_STRING", "text/plain", "STRING", "TEXT"];
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_CHECKED: usize = 1024 * 1024;
/// Chromium verwirft den gelesenen Text, wenn sich die Zwischenablage ändert, bevor die Seite ihn hat.
/// Deshalb ändert sie sich erst so lange nach dem letzten Lesen wieder: für den nächsten Text …
const QUIET_BEFORE_NEXT: Duration = Duration::from_millis(500);
/// … und für den alten Inhalt. Ein träges Programm fügte sonst ihn ein, und er kann ein Passwort sein.
const QUIET_BEFORE_RESTORE: Duration = Duration::from_secs(3);
/// Ein Programm, das ständig mitliest, hält nichts länger auf.
const MAX_QUIET: Duration = Duration::from_secs(5);
/// Davon holt sich Mutter immer sofort eine Sicherungskopie (meta-clipboard-manager.c).
const COPIED_BY_MUTTER: [&str; 9] =
    ["image/tiff", "image/bmp", "image/gif", "image/jpeg", "image/webp", "image/png", "image/svg+xml", "text/plain", TEXT];

/// Inhalt der Zwischenablage, je Typ einmal. Leer heißt: Zwischenablage ist leer.
type Content = Vec<(String, Arc<[u8]>)>;

#[derive(Default)]
struct State {
    /// Was wir anbieten. Gilt nur, solange `ours` wahr ist.
    offer: Content,
    /// Inhalt des Nutzers, der noch zurückgegeben werden muss.
    saved: Option<Content>,
    ours: bool,
    /// Typen, die ein anderes Programm gerade anbietet.
    foreign: Vec<String>,
    /// Wann das letzte Einfügen fertig war und wann danach zuletzt jemand gelesen hat.
    pasted: Option<Instant>,
    used: Option<Instant>,
}

/// Unser Angebot, das gerade in der Zwischenablage liegt.
#[derive(Default)]
struct Offer {
    /// Zählt hoch, sobald Mutter ein neues Angebot von uns meldet.
    number: u64,
    /// Ob Mutter mit seiner eigenen Sicherungskopie fertig ist.
    copied: bool,
    /// Anfragen von Programmen: gestellt, beantwortet und davon erfolgreich.
    asked: u64,
    answered: u64,
    read: u64,
}

pub struct Clipboard {
    portal: Portal,
    session: Arc<Session<RemoteDesktop>>,
    state: Mutex<State>,
    current: watch::Sender<Offer>,
    /// Nur einer ändert die Zwischenablage: das Einfügen oder das Zurückgeben.
    turn: Turn<()>,
    listener: OnceLock<AbortHandle>,
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        if let Some(listener) = self.listener.get() {
            listener.abort();
        }
    }
}

pub struct Pasted {
    /// Ob nach dem Tastendruck ein Programm den Text abgeholt hat.
    pub delivered: bool,
    /// Typen des alten Inhalts, die sich nicht sichern ließen.
    pub lost: Vec<String>,
}

impl Clipboard {
    /// Muss vor `Start` laufen: Das Portal meldet den aktuellen Inhalt schon beim Sitzungsbeginn.
    pub async fn request(session: Arc<Session<RemoteDesktop>>) -> ashpd::Result<Arc<Self>> {
        let portal = Portal::new().await?;
        portal.request(&session, RequestClipboardOptions::default()).await?;
        let this = Arc::new(Self {
            portal,
            session,
            state: Mutex::default(),
            current: watch::Sender::default(),
            turn: Turn::default(),
            listener: OnceLock::new(),
        });
        let (ready, subscribed) = oneshot::channel();
        let listener = tokio::spawn(follow(Arc::downgrade(&this), ready));
        let _ = this.listener.set(listener.abort_handle());
        subscribed.await.map_err(|_| ashpd::Error::NoResponse)?;
        Ok(this)
    }

    /// Der Text, den `Strg+V` jetzt einfügen würde. Solange der erste Wert lebt, ändert der Daemon daran nichts.
    pub async fn text(&self) -> Result<(MutexGuard<'_, ()>, String), String> {
        let turn = self.turn.lock().await;
        let kind = {
            let state = self.state.lock().unwrap();
            if state.ours {
                let text = state.offer.iter().find(|(kind, _)| kind == TEXT);
                return Ok((turn, text.map_or(String::new(), |(_, data)| String::from_utf8_lossy(data).into_owned())));
            }
            state.foreign.iter().find(|kind| TEXT_ALIASES.contains(&kind.as_str())).cloned()
        };
        let Some(kind) = kind else { return Ok((turn, String::new())) };
        match timeout(Duration::from_secs(2), self.read(&kind, MAX_CHECKED)).await {
            Ok(Ok(data)) => Ok((turn, String::from_utf8_lossy(&data).into_owned())),
            _ => Err("Not pasted, because the text in the clipboard could not be checked".into()),
        }
    }

    /// Kehrt zurück, sobald der Text abgeholt ist. Den alten Inhalt gibt es danach im Hintergrund zurück.
    pub async fn paste(self: &Arc<Self>, text: &str, chord: &str, input: &Input) -> Result<Pasted, String> {
        let _turn = self.turn.lock().await;
        self.finish().await;
        let (saved, lost) = self.save().await?;
        self.state.lock().unwrap().saved = Some(saved);
        tokio::spawn(restore_later(Arc::downgrade(self)));

        let bytes: Arc<[u8]> = text.as_bytes().into();
        self.offer(TEXT_ALIASES.iter().map(|t| (t.to_string(), bytes.clone())).collect()).await?;
        let before = self.current.borrow().read;
        input.chord(chord).await?;
        let delivered = self.wait(Duration::from_millis(1000), |offer| offer.read > before).await;
        if delivered {
            let _ = timeout(Duration::from_secs(5), self.settle()).await;
        }
        self.touch();
        self.state.lock().unwrap().pasted = Some(Instant::now());
        Ok(Pasted { delivered, lost })
    }

    fn touch(&self) {
        self.state.lock().unwrap().used = Some(Instant::now());
    }

    /// Bis wann noch zu warten ist, damit so lange niemand mehr gelesen hat.
    fn busy_until(&self, quiet: Duration) -> Option<Instant> {
        let state = self.state.lock().unwrap();
        Some((state.used? + quiet).min(state.pasted? + MAX_QUIET)).filter(|end| *end > Instant::now())
    }

    /// Wartet, bis das vorige Einfügen auch in einem trägen Programm fertig ist.
    pub async fn finish(&self) {
        while let Some(end) = self.busy_until(QUIET_BEFORE_NEXT) {
            sleep_until(end).await;
        }
    }

    /// Wartet, bis alle Anfragen beantwortet sind und keine mehr kommt. Browser lesen beim Einfügen zweimal,
    /// und jede Anfrage läuft durch drei Prozesse, die unter Last auch einmal stocken.
    async fn settle(&self) {
        loop {
            // Mutter lehnt es ab, das eigene Angebot zu lesen. Bis zur Absage sind aber alle älteren Anfragen da.
            let _ = self.portal.selection_read(&self.session, TEXT).await;
            let mut current = self.current.subscribe();
            let asked = current.wait_for(|offer| offer.answered == offer.asked).await.map_or(0, |offer| offer.asked);
            if !self.wait(Duration::from_millis(50), |offer| offer.asked > asked).await {
                return;
            }
        }
    }

    /// Gibt den alten Inhalt sofort zurück, falls noch nötig: beim Sitzungsende und nach dem Not-Aus.
    pub async fn restore(&self) {
        let _turn = self.turn.lock().await;
        self.give_back().await;
    }

    async fn give_back(&self) {
        let Some(saved) = self.state.lock().unwrap().saved.take() else { return };
        if !self.state.lock().unwrap().ours {
            return; // Inzwischen wurde etwas Neues kopiert, das hat Vorrang.
        }
        let result = if saved.is_empty() {
            // Mutter merkt sich den letzten Text und böte ihn nach dem Leeren wieder an.
            // Ein Typ, den Mutter nicht kennt, löscht diese Kopie vorher.
            let result = match self.set(&["application/x-stoop-empty"]).await {
                Ok(()) => self.set(&[]).await,
                e => e,
            };
            let mut state = self.state.lock().unwrap();
            (state.ours, state.offer) = (false, Content::new());
            result
        } else {
            self.offer(saved).await
        };
        if let Err(e) = result {
            log!("Clipboard not restored: {e}");
        }
    }

    async fn offer(&self, content: Content) -> Result<(), String> {
        let types: Vec<String> = content.iter().map(|(t, _)| t.clone()).collect();
        {
            let mut state = self.state.lock().unwrap();
            state.offer = content;
            state.ours = true;
        }
        self.set(&types.iter().map(String::as_str).collect::<Vec<_>>()).await
    }

    /// Wartet, bis das Angebot gilt und Mutter seine Sicherungskopie davon hat. Danach liest nur noch,
    /// wer wirklich einfügt.
    async fn set(&self, types: &[&str]) -> Result<(), String> {
        let next = self.current.borrow().number + 1;
        self.portal.set_selection(&self.session, SetSelectionOptions::default().set_mime_types(types)).await.map_err(|e| e.to_string())?;
        if types.is_empty() || self.wait(Duration::from_secs(5), |offer| offer.number >= next && offer.copied).await {
            return Ok(());
        }
        Err("GNOME did not take over the clipboard in time".into())
    }

    async fn wait(&self, max: Duration, reached: impl FnMut(&Offer) -> bool) -> bool {
        let mut current = self.current.subscribe();
        matches!(timeout(max, current.wait_for(reached)).await, Ok(Ok(_)))
    }

    /// Aktueller Inhalt und die Typen, die sich nicht lesen ließen.
    async fn save(&self) -> Result<(Content, Vec<String>), String> {
        let types = {
            let mut state = self.state.lock().unwrap();
            let unfinished = state.saved.take();
            if state.ours {
                // Was wir anbieten, ist der zurückgegebene Inhalt des Nutzers, außer die vorige
                // Aktion wurde abgebrochen. Dann liegt er noch in `saved`.
                return Ok((unfinished.unwrap_or_else(|| state.offer.clone()), Vec::new()));
            }
            state.foreign.clone()
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let has_utf8 = types.iter().any(|t| t == TEXT);
        let (mut content, mut lost, mut left) = (Content::new(), Vec::new(), MAX_BYTES);
        // Ohne Schrägstrich sind es interne X11-Ziele wie TARGETS, außer den bekannten Textnamen.
        for kind in types.iter().filter(|t| t.contains('/') || TEXT_ALIASES.contains(&t.as_str())) {
            if has_utf8 && kind != TEXT && TEXT_ALIASES.contains(&kind.as_str()) {
                continue; // Derselbe Text unter anderem Namen, unten ergänzt.
            }
            match timeout_at(deadline, self.read(kind, left)).await.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())) {
                Ok(data) => {
                    left -= data.len();
                    content.push((kind.clone(), data.into()));
                }
                Err(e) => {
                    log!("Clipboard: {kind} not saved: {e}");
                    lost.push(kind.clone());
                }
            }
        }
        if let Some(text) = content.iter().find(|(t, _)| t == TEXT).map(|(_, data)| data.clone()) {
            let aliases = types.iter().filter(|t| *t != TEXT && TEXT_ALIASES.contains(&t.as_str()));
            content.extend(aliases.map(|t| (t.clone(), text.clone())));
        }
        if content.is_empty() && !lost.is_empty() {
            return Err(format!("Nothing was pasted because the current clipboard could not be saved ({})", lost.join(", ")));
        }
        Ok((content, lost))
    }

    async fn read(&self, kind: &str, max: usize) -> io::Result<Vec<u8>> {
        let fd = self.portal.selection_read(&self.session, kind).await.map_err(io::Error::other)?;
        let mut data = Vec::new();
        pipe::Receiver::from_owned_fd(fd.into())?.take(max as u64 + 1).read_to_end(&mut data).await?;
        if data.len() > max { Err(io::ErrorKind::FileTooLarge.into()) } else { Ok(data) }
    }

    /// Beantwortet eine Anfrage nach Angebot `number`. `copy` heißt: Mutter fragt für seine Sicherungskopie.
    async fn serve(&self, kind: String, serial: u32, number: u64, copy: bool) {
        let data = self.state.lock().unwrap().offer.iter().find(|(t, _)| *t == kind).map(|(_, data)| data.clone());
        let result = async {
            let data = data.ok_or(io::ErrorKind::NotFound)?;
            let fd = self.portal.selection_write(&self.session, serial).await.map_err(io::Error::other)?;
            pipe::Sender::from_owned_fd(fd.into())?.write_all(&data).await
        };
        let result = timeout(Duration::from_secs(5), result).await.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
        let _ = self.portal.selection_write_done(&self.session, serial, result.is_ok()).await;
        if !copy {
            self.touch();
        }
        self.current.send_modify(|offer| match copy {
            _ if offer.number != number => {} // Gehört zu einem früheren Angebot.
            true => offer.copied = true,
            false => {
                offer.answered += 1;
                offer.read += u64::from(result.is_ok());
            }
        });
        if let Err(e) = result {
            log!("Clipboard: transfer as {kind} failed: {e}");
        }
    }
}

/// Gibt den alten Inhalt zurück, sobald das Einfügen vorbei ist und lange genug niemand mehr gelesen hat.
async fn restore_later(clipboard: Weak<Clipboard>) {
    while let Some(this) = clipboard.upgrade() {
        if let Some(end) = this.busy_until(QUIET_BEFORE_RESTORE) {
            drop(this); // Hält eine beendete Sitzung nicht am Leben.
            sleep_until(end).await;
            continue;
        }
        let _turn = this.turn.lock().await;
        // Beim Warten auf den Vortritt kann ein weiteres Einfügen gelaufen sein.
        if this.busy_until(QUIET_BEFORE_RESTORE).is_none() {
            return this.give_back().await;
        }
    }
}

/// Der Daemon hat nie mehr als eine Sitzung, deshalb gehört jedes Signal zu ihr.
///
/// Ein gemeinsamer Strom hält die Reihenfolge, denn nur an ihr ist Mutters Sicherungskopie zu erkennen:
/// Sie ist immer die erste Anfrage, nachdem ein neues Angebot gilt.
async fn follow(clipboard: Weak<Clipboard>, ready: oneshot::Sender<()>) -> ashpd::Result<()> {
    let portal = Portal::new().await?;
    let mut signals = portal.receive_all_signals().await?;
    let _ = ready.send(());
    let mut copy_due = false;
    while let Some(signal) = signals.next().await {
        let Some(clipboard) = clipboard.upgrade() else { break };
        let (header, body) = (signal.header(), signal.body());
        match header.member().map(|name| name.as_str()) {
            Some("SelectionOwnerChanged") => {
                let (_, owner): (OwnedObjectPath, SelectionOwnerChanged) = body.deserialize()?;
                let ours = owner.session_is_owner() == Some(true);
                {
                    let mut state = clipboard.state.lock().unwrap();
                    state.ours = ours;
                    state.foreign = if ours { Vec::new() } else { owner.mime_types().to_vec() };
                }
                copy_due = ours && owner.mime_types().iter().any(|t| COPIED_BY_MUTTER.contains(&t.as_str()));
                if ours {
                    clipboard
                        .current
                        .send_modify(|offer| *offer = Offer { number: offer.number + 1, copied: !copy_due, ..Offer::default() });
                }
            }
            Some("SelectionTransfer") => {
                let (_, kind, serial): (OwnedObjectPath, String, u32) = body.deserialize()?;
                let (number, copy) = (clipboard.current.borrow().number, std::mem::take(&mut copy_due));
                if !copy {
                    clipboard.touch();
                    clipboard.current.send_modify(|offer| offer.asked += 1);
                }
                tokio::spawn(async move { clipboard.serve(kind, serial, number, copy).await });
            }
            _ => {}
        }
    }
    Ok(())
}
