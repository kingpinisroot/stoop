//! Layout of the window, from top to bottom.

use iced::{
    Alignment, Color, Element, Length, Padding, Pixels,
    widget::{Space, button, column, container, mouse_area, pick_list, progress_bar, row, scrollable, text, text_input, toggler},
};

use crate::{
    agent::Access,
    app::{App, Disclosure, Kind, Message, Offer, Tab},
    management::{Action as ModelAction, Entry, Item},
    models::State,
    orb::{Icon, tone},
    providers::{Field, Key, Provider, Typed},
    settings::{Engine, Language},
    theme::{self, ACCENT, AMBER, BASE, BOLD, DANGER, DANGER_TEXT, GREEN, HOVER, MUTED, RAISED, SURFACE, TEXT},
    voice::{
        piper::{VOICES, Voice},
        stt::Place,
    },
    voices::Sample,
};

const SMALL: f32 = 13.0;

type View<'a> = Element<'a, Message>;

pub fn view(app: &App) -> View<'_> {
    let tab = match app.tab {
        Tab::Control => control(app),
        Tab::Voice => voices(app),
        Tab::Providers => providers(app),
    };
    let sides = Padding { top: 0.0, right: 20.0, bottom: 0.0, left: 20.0 };
    // The kill switch hangs on the bottom edge, so no tab can move it.
    let page = column![
        header(app),
        container(tab).height(Length::Fill).padding(sides).clip(true),
        container(kill(app)).padding(sides.top(12).bottom(20))
    ];
    container(page).width(Length::Fill).height(Length::Fill).style(theme::window).into()
}

fn control(app: &App) -> View<'_> {
    column![
        app.orb.view(app.is_talkable().then_some(Message::Talk(true)), 164.0, false),
        state(app),
        Space::new().height(14),
        mode(app),
        Space::new().height(12),
        voice(app),
        Space::new().height(12),
        match (&app.disclosure, &app.offer) {
            (Some(disclosure), _) => consent(disclosure, !app.is_locked()),
            (None, Some(offer)) => download(offer, !app.is_locked() && app.management.work.is_none()),
            (None, None) => ticker(app),
        },
        Space::new().height(12),
        command(app),
    ]
    .into()
}

fn header(app: &App) -> View<'_> {
    let tab = |label, tab| {
        let (normal, color) = if app.tab == tab { (HOVER, TEXT) } else { (Color::TRANSPARENT, MUTED) };
        let label = text(label).size(SMALL).font(BOLD);
        button(label).padding([6, 12]).style(theme::fill(normal, RAISED, color, 8.0)).on_press(Message::Tab(tab))
    };
    let small = |icon: Icon, message| {
        button(icon.view(16.0, MUTED)).padding(8).style(theme::fill(Color::TRANSPARENT, RAISED, MUTED, 8.0)).on_press(message)
    };
    let bar = row![
        text("stoop").size(14).font(BOLD),
        Space::new().width(Length::Fill),
        tab("Control", Tab::Control),
        tab("Voice", Tab::Voice),
        tab("Providers", Tab::Providers),
        Space::new().width(Length::Fill),
        small(Icon::Minimize, Message::Minimize),
        small(Icon::Close, Message::Close)
    ]
    .spacing(2)
    .align_y(Alignment::Center)
    .padding(Padding { top: 8.0, right: 8.0, bottom: 0.0, left: 20.0 });
    mouse_area(bar).on_press(Message::Drag).into()
}

fn state(app: &App) -> View<'_> {
    let title = text(app.title()).size(20).font(BOLD).color(tone(app.mood()));
    // Always room for two lines so nothing jumps below.
    let hint = container(text(app.hint()).size(SMALL).color(MUTED).center().width(Length::Fill)).height(36).clip(true);
    column![title, hint].spacing(4).align_x(Alignment::Center).width(Length::Fill).into()
}

/// One of several choices next to each other
fn choice<'a>(label: &'a str, active: bool, on: Color, tint: Color, message: Option<Message>) -> View<'a> {
    let (normal, hovered, color) = if active { (tint, tint, on) } else { (Color::TRANSPARENT, RAISED, MUTED) };
    button(text(label).size(14).font(BOLD).center().width(Length::Fill))
        .width(Length::Fill)
        .padding(9)
        .style(theme::fill(normal, hovered, color, 9.0))
        .on_press_maybe(message)
        .into()
}

fn mode(app: &App) -> View<'_> {
    let choice =
        |label, access, on, tint| choice(label, app.access == access, on, tint, (!app.is_locked()).then_some(Message::Access(access)));
    let switch = container(
        row![choice("Safe", Access::Safe, TEXT, HOVER), choice("Full Access", Access::Full, AMBER, AMBER.scale_alpha(0.18))].spacing(4),
    )
    .padding(4)
    .style(theme::card);
    let about = match app.access {
        Access::Safe => text("Asks before anything risky").color(MUTED),
        Access::Full => text("At your own risk: rarely asks").color(AMBER),
    };
    let turbo = toggle("Turbo", app.turbo, Message::Turbo, !app.is_locked());
    // The floating orb draws it.
    let marker = toggle("Marker", !app.settings.marker_hidden && app.is_floating(), Message::Marker, app.is_floating());
    let below = row![about.size(12).width(Length::Fill), marker, turbo].spacing(8).padding([0, 12]).align_y(Alignment::Center);
    column![switch, below].spacing(8).into()
}

fn toggle<'a>(label: &'a str, on: bool, message: fn(bool) -> Message, enabled: bool) -> View<'a> {
    let switch = toggler(on).label(label).size(17).text_size(12).spacing(6).style(theme::switch);
    switch.on_toggle_maybe(enabled.then_some(message)).into()
}

fn voice(app: &App) -> View<'_> {
    let free = !app.is_locked();
    let picker = pick_list(app.backends.as_slice(), app.backend.clone(), Message::Backend)
        .text_size(SMALL)
        .padding([6, 10])
        .width(132)
        .placeholder("No speech model")
        .style(theme::picker)
        .menu_style(theme::menu);
    // `pick_list` has no "locked" state, so only the name is shown then.
    let picker: View = if free {
        picker.into()
    } else {
        let name = app.backend.as_ref().map(ToString::to_string).unwrap_or_default();
        container(text(name).size(SMALL).color(MUTED)).padding([6, 10]).width(132).into()
    };
    let place = app.backend.as_ref().map(|backend| match backend.place() {
        Place::Local => badge("Local", GREEN),
        Place::Cloud => badge("Cloud", AMBER),
    });
    let languages = Language::ALL.map(|language| {
        let active = app.settings.language == language;
        let (normal, color) = if active { (HOVER, TEXT) } else { (Color::TRANSPARENT, MUTED) };
        button(text(language.name()).size(12).font(BOLD))
            .padding([6, 8])
            .style(theme::fill(normal, HOVER, color, 7.0))
            .on_press_maybe(free.then_some(Message::Language(language)))
            .into()
    });
    // Hands-free can be turned off during a run too, but not on.
    let hands_free = toggle("Hands-free", app.hands_free, Message::HandsFree, free || app.hands_free);
    // Harmless at any time, just like the shortcut for it.
    let orb = toggle(if app.is_floating() { "Orb On" } else { "Orb Off" }, app.is_floating(), Message::Float, true);
    let speak = toggle("Read results", app.settings.speak_results && app.can_speak, Message::Speak, free && app.can_speak);
    let rows = column![
        row![picker, place, Space::new().width(Length::Fill), row(languages).spacing(2)].spacing(8).align_y(Alignment::Center),
        row![hands_free, Space::new().width(Length::Fill), orb, Space::new().width(Length::Fill), speak].align_y(Alignment::Center),
    ];
    container(rows.spacing(12)).padding(12).style(theme::card).into()
}

fn badge<'a>(label: &'a str, color: Color) -> View<'a> {
    container(text(label).size(11).font(BOLD)).padding([3, 7]).style(theme::badge(color)).into()
}

const TICKER: f32 = 104.0;
/// One line in the ticker. Four of them are fully visible, none half.
const LINE: Pixels = Pixels(21.0);

fn ticker(app: &App) -> View<'_> {
    if app.lines.is_empty() {
        let empty = text("What the agent does shows up here").size(SMALL).color(MUTED);
        return container(empty).center_x(Length::Fill).center_y(TICKER).style(theme::card).into();
    }
    let lines = app.lines.iter().map(|line| {
        let color = match line.kind {
            Kind::Task => ACCENT,
            Kind::Step => MUTED,
            Kind::Failure | Kind::Stopped => DANGER_TEXT,
            Kind::Answer => TEXT,
        };
        let mark = match line.kind {
            Kind::Task => "You",
            Kind::Step => "Done",
            Kind::Failure => "Failed",
            Kind::Stopped => "Stopped",
            Kind::Answer => "stoop",
        };
        row![
            text(mark).size(12).line_height(LINE).font(BOLD).color(color).width(50),
            text(&line.text).size(SMALL).line_height(LINE).color(if line.kind == Kind::Step { MUTED } else { TEXT })
        ]
        .spacing(6)
        .into()
    });
    let list = column(lines).padding(Padding::ZERO.right(10)).width(Length::Fill);
    container(
        scrollable(list)
            .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(4).scroller_width(4)))
            .anchor_bottom()
            .width(Length::Fill)
            .style(theme::scroll),
    )
    .padding(Padding::from([(TICKER - 4.0 * LINE.0) / 2.0, 14.0]).right(4))
    .height(TICKER)
    .style(theme::card)
    .into()
}

fn action<'a>(label: &'a str, message: Message, normal: Color, color: Color) -> button::Button<'a, Message> {
    button(text(label).size(SMALL).font(BOLD)).padding([7, 14]).style(theme::fill(normal, HOVER, color, 8.0)).on_press(message)
}

/// Once for every provider and server, before the first screenshot goes there.
fn consent(Disclosure { to, .. }: &Disclosure, enabled: bool) -> View<'_> {
    let answer = |label, yes, normal, color| {
        let press = enabled.then_some(Message::Consent(yes));
        action(label, Message::Consent(yes), normal, color).padding([6, 14]).on_press_maybe(press)
    };
    let answers = row![answer("Allow", true, ACCENT, BASE), answer("Not now", false, RAISED, TEXT)].spacing(8);
    let content = column![text(question(&to.host)).size(12), answers].spacing(5);
    container(content).padding([10, 12]).width(Length::Fill).height(TICKER).style(theme::card).into()
}

/// Of a long name only the end is shown, because that is what says who owns the server.
fn question(host: &str) -> String {
    let excess = host.chars().count().saturating_sub(40);
    let host: String = if excess == 0 { host.into() } else { ['…'].into_iter().chain(host.chars().skip(excess)).collect() };
    format!("Every step sends a screenshot to {host}. Close what it should not see. Allow this from now on?")
}

fn download(offer: &Offer, enabled: bool) -> View<'_> {
    let press = |label, yes, normal, color| {
        let message = Message::Download(yes);
        action(label, message.clone(), normal, color).on_press_maybe(enabled.then_some(message))
    };
    let size = |bytes: u64| bytes / 1_000_000;
    let content = match offer.done {
        None => column![
            text(format!(
                "{} is not on this computer yet. Download {} MB from huggingface.co? Your voice stays here.",
                offer.models[0].name,
                size(offer.total()).max(1)
            ))
            .size(SMALL),
            row![press("Download", true, ACCENT, BASE), press("Not now", false, RAISED, TEXT)].spacing(8),
        ],
        Some(done) => column![
            text(format!("Downloading {}: {} of {} MB", offer.models[0].name, size(done), size(offer.total()))).size(SMALL),
            progress_bar(0.0..=offer.total() as f32, done as f32).girth(6).style(theme::progress),
            press("Cancel", false, RAISED, TEXT),
        ],
    };
    container(content.spacing(10)).padding(14).width(Length::Fill).height(TICKER).style(theme::card).into()
}

fn command(app: &App) -> View<'_> {
    let free = !app.is_locked();
    let running = app.run.is_some() || app.foreign;
    let field = text_input(if running { "Working on it" } else { "Type a task" }, &app.draft)
        .on_input_maybe(free.then_some(Message::Draft))
        .on_submit(Message::Submit)
        .size(14)
        .padding([12, 14])
        .style(theme::input);
    let (icon, message) = if running {
        (Icon::Stop, Some(Message::Cancel))
    } else {
        (Icon::Send, (free && !app.draft.trim().is_empty()).then_some(Message::Submit))
    };
    let (normal, hovered, color) = if message.is_some() { (ACCENT, TEXT, BASE) } else { (SURFACE, SURFACE, MUTED) };
    let send = button(icon.view(20.0, color)).padding(12).style(theme::fill(normal, hovered, color, 12.0)).on_press_maybe(message);
    // stoop can only end a foreign run.
    let pause = (app.run.is_some() || app.paused).then(|| {
        let icon = if app.paused { Icon::Play } else { Icon::Pause };
        button(icon.view(20.0, TEXT)).padding(12).style(theme::fill(RAISED, HOVER, TEXT, 12.0)).on_press(Message::Pause(!app.paused))
    });
    row![field, pause, send].spacing(8).align_y(Alignment::Center).into()
}

const DISCLAIMER: &str = "Benchmarked with DeepSeek and Gemini 3.5 Flash-Lite only. \
                          Custom OpenAI-compatible providers are unverified for click accuracy and speed.";

/// Everything here is locked while an agent runs. Otherwise it could send your screen to another server.
fn providers(app: &App) -> View<'_> {
    let (form, free) = (&app.providers, !app.is_locked());
    let choices = Provider::ALL
        .map(|provider| choice(provider.name(), form.chosen == provider, TEXT, HOVER, free.then_some(Message::Provider(provider))));
    let title = |label| text(label).size(14).font(BOLD);
    let field = |field: Field, hint| {
        text_input(hint, form.typed(field))
            .secure(field.is_secret())
            .on_input_maybe(free.then_some(move |typed| Message::Field(field, Typed(typed))))
            .on_submit(Message::Save)
            .size(SMALL)
            .padding([8, 12])
            .style(theme::field)
    };
    let key = |label, name: Field| {
        let is_saved = form.key(name) == Key::Saved;
        let state = if form.key(name) == Key::Missing { badge("Not set", MUTED) } else { badge("Set", GREEN) };
        let clear = is_saved.then(|| {
            button(text("Clear").size(12).font(BOLD))
                .padding([4, 8])
                .style(theme::fill(Color::TRANSPARENT, HOVER, DANGER_TEXT, 7.0))
                .on_press_maybe(free.then_some(Message::Clear(name)))
        });
        // The same height with and without the button
        let head = row![label, Space::new().width(Length::Fill), clear, state].spacing(6).height(24).align_y(Alignment::Center);
        column![head, field(name, if is_saved { "Saved. Type to replace it" } else { "API key" })].spacing(6)
    };
    let small = |label| text(label).size(12).color(MUTED);
    let card = |content| container(content).padding(12).width(Length::Fill).style(theme::card);
    let custom = column![
        title("Custom (OpenAI-compatible)"),
        row![small("Base URL").width(64), field(Field::Url, "http://localhost:11434/v1")].align_y(Alignment::Center),
        row![small("Model").width(64), field(Field::Model, "Name of the model")].align_y(Alignment::Center),
        key(small("API Key (optional)"), Field::Key),
        small(DISCLAIMER),
    ];
    let list = column![
        small("Active provider"),
        container(row(choices).spacing(4)).padding(4).style(theme::card),
        card(key(title("DeepSeek"), Field::DeepSeek)),
        card(key(title("Gemini"), Field::Gemini)),
        card(custom.spacing(8)),
    ];
    let list = scrollable(list.spacing(8).padding(Padding::ZERO.top(8)))
        .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(4).scroller_width(4)))
        .height(Length::Fill)
        .style(theme::scroll);
    let (said, color) = match &form.feedback {
        _ if app.is_down() => ("Locked by the kill switch", MUTED),
        _ if !free => ("Locked while an agent is running", MUTED),
        Some(Ok(done)) => (done.as_str(), GREEN),
        Some(Err(why)) => (why.as_str(), DANGER_TEXT),
        None => ("Stored in ~/.config/stoop/.env, only for you", MUTED),
    };
    let save = button(text("Save").size(14).font(BOLD))
        .padding([10, 22])
        .style(theme::fill(ACCENT, TEXT, BASE, 10.0))
        .on_press_maybe(free.then_some(Message::Save));
    let said = container(text(said).size(12).color(color)).height(32).align_y(Alignment::Center).width(Length::Fill).clip(true);
    column![list, row![said, save].spacing(12).align_y(Alignment::Center)].spacing(12).into()
}

/// A small button at the end of a line
fn small_action<'a>(label: &'a str, color: Color, message: Option<Message>) -> View<'a> {
    button(text(label).size(12).font(BOLD).center().width(Length::Fill))
        .padding([6, 0])
        .width(72)
        .style(theme::fill(RAISED, HOVER, color, 7.0))
        .on_press_maybe(message)
        .into()
}

/// Plays what a result sounds like. The same button silences it, and that always works.
fn preview(app: &App, sample: Sample) -> View<'_> {
    if app.sample() == Some(sample) {
        return small_action("Stop", ACCENT, Some(Message::Preview(None)));
    }
    small_action("Preview", TEXT, (!app.is_locked()).then_some(Message::Preview(Some(sample))))
}

fn megabytes(bytes: u64) -> u64 {
    (bytes / 1_000_000).max(1)
}

fn voice_line<'a>(app: &'a App, voice: &'static Voice) -> View<'a> {
    let (free, missing) = (!app.is_locked(), app.voices.missing(voice));
    let is_chosen = app.settings.voice(voice.language) == voice;
    let (status, color) = match missing {
        0 => (format!("Installed, {} MB", megabytes(voice.bytes())), GREEN),
        missing => (format!("Not installed, {} MB", megabytes(missing)), MUTED),
    };
    let name = row![text(voice.name).size(14).font(BOLD), is_chosen.then(|| text("Chosen").size(12).color(ACCENT))];
    let about = column![name.spacing(6).align_y(Alignment::Center), text(status).size(12).color(color)].spacing(1);
    let choose = button(about)
        .width(Length::Fill)
        .padding([4, 10])
        .style(theme::fill(if is_chosen { RAISED } else { Color::TRANSPARENT }, RAISED, TEXT, 9.0))
        .on_press_maybe(free.then_some(Message::Choose(voice)));
    // One download at a time
    let can_change = free && app.management.work.is_none() && app.voices.fetch.is_none();
    let manage = if missing == 0 {
        small_action("Remove", DANGER_TEXT, can_change.then_some(Message::Remove(voice)))
    } else {
        small_action("Download", TEXT, can_change.then_some(Message::Fetch(Some(voice))))
    };
    row![choose, preview(app, Sample::Voice(voice)), manage].spacing(6).align_y(Alignment::Center).into()
}

/// Everything here is locked while an agent runs, except silence.
fn voices(app: &App) -> View<'_> {
    if app.management.open {
        return management(app);
    }
    let (free, settings) = (!app.is_locked(), &app.settings);
    let small = |label| text(label).size(12).color(MUTED);
    let engine = |label, engine, there: bool| {
        choice(label, settings.speech_engine == engine, TEXT, HOVER, (free && there).then_some(Message::Engine(engine)))
    };
    let language = |label, language| {
        choice(label, settings.speech_language == language, TEXT, HOVER, free.then_some(Message::SpokenLanguage(language)))
    };
    let card = |content| container(content).padding(4).width(Length::Fill).style(theme::card);
    let engines =
        row![engine("Piper (neural)", Engine::Piper, true), engine("System (spd-say)", Engine::System, app.voices.speaker.has_system()),];
    let languages = row![language("Auto", Language::Auto), language("German", Language::De), language("English", Language::En)];
    let about = match (settings.speech_language, settings.language) {
        (Language::Auto, Language::Auto) => "Results are read in the language they are written in",
        (Language::Auto, Language::De) => "Results are read in German, as set on the Control tab",
        (Language::Auto, Language::En) => "Results are read in English, as set on the Control tab",
        (Language::De, _) => "Every result is read with the German voice",
        (Language::En, _) => "Every result is read with the English voice",
    };
    let manage = button(text("Model management").size(12).font(BOLD))
        .padding([0, 6])
        .style(theme::fill(Color::TRANSPARENT, RAISED, ACCENT, 6.0))
        .on_press_maybe(free.then_some(Message::Management(true)));
    let head = row![small("Read results with").width(Length::Fill), manage].align_y(Alignment::Center);
    let mut list = column![head, card(engines.spacing(4)), card(languages.spacing(4)), small(about)].spacing(8);
    for (title, language) in [("German voice", Language::De), ("English voice", Language::En)] {
        let lines: View = match settings.speech_engine {
            Engine::Piper => {
                let voices = VOICES.iter().filter(|voice| voice.language == language);
                column(voices.map(|voice| voice_line(app, voice))).spacing(2).into()
            }
            Engine::System => {
                let about = container(small("As set up in the system")).width(Length::Fill).padding([4, 10]);
                row![about, preview(app, Sample::System(language))].spacing(6).align_y(Alignment::Center).into()
            }
        };
        let title = container(text(title).size(14).font(BOLD)).padding(Padding { top: 2.0, right: 10.0, bottom: 0.0, left: 10.0 });
        list = list.push(container(column![title, lines].spacing(4)).padding([8, 6]).width(Length::Fill).style(theme::card));
    }
    let list = scrollable(list.padding(Padding::ZERO.top(8)))
        .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(4).scroller_width(4)))
        .height(Length::Fill)
        .style(theme::scroll);
    column![list, voices_status(app)].spacing(12).into()
}

fn management(app: &App) -> View<'_> {
    let free = !app.is_locked();
    let title = row![
        text("Model management").font(BOLD).size(15).width(Length::Fill),
        small_action("Back", TEXT, free.then_some(Message::Management(false))),
    ]
    .align_y(Alignment::Center);
    let mut list = column![updates(app)].spacing(8);
    let mut previous = "";
    for entry in &app.management.entries {
        let section = match entry.item {
            Item::Speech(_) => "Speech recognition",
            Item::Runtime => "Shared Piper runtime",
            Item::Voice(voice) if voice.language == Language::De => "German voices",
            Item::Voice(_) => "English voices",
        };
        if previous != section {
            list = list.push(text(section).font(BOLD).size(SMALL).color(MUTED));
            previous = section;
        }
        list = list.push(model_line(app, entry));
    }
    let list = scrollable(list.padding(Padding::ZERO.right(8)))
        .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(4).scroller_width(4)))
        .height(Length::Fill)
        .style(theme::scroll);
    column![title, list, voices_status(app)].padding(Padding::ZERO.top(8)).spacing(10).into()
}

fn model_line<'a>(app: &App, entry: &Entry) -> View<'a> {
    let (state, color) = match entry.state {
        State::Verified if entry.item == Item::Runtime => ("Executable verified", GREEN),
        State::Verified if entry.linked() => ("Verified (linked)", GREEN),
        State::Installed if entry.linked() => ("Linked", TEXT),
        State::Corrupted if entry.linked() => ("Corrupted (linked)", DANGER_TEXT),
        State::Verified => ("Verified", GREEN),
        State::Installed => ("Installed", TEXT),
        State::Partial => ("Partial", AMBER),
        State::Corrupted => ("Corrupted", DANGER_TEXT),
        State::NotInstalled => ("Not installed", MUTED),
    };
    let about = column![
        text(entry.item.name()).font(BOLD).size(SMALL),
        text(format!("{state} · {} MB", megabytes(entry.bytes))).size(12).color(color),
    ]
    .spacing(2)
    .width(Length::Fill);
    let mut line = row![about].spacing(4).align_y(Alignment::Center);
    for (action, label, color) in [
        (ModelAction::Verify, "Verify", TEXT),
        (ModelAction::Download, if entry.state == State::Partial { "Resume" } else { "Download" }, ACCENT),
        (ModelAction::Repair, "Repair", AMBER),
        (ModelAction::Remove, "Remove", DANGER_TEXT),
    ] {
        if entry.allows(action) {
            line = line.push(small_action(label, color, app.can_manage().then_some(Message::Manage(entry.item, action))));
        }
    }
    container(line).padding([8, 10]).style(theme::card).into()
}

fn updates(app: &App) -> View<'_> {
    let free = !app.is_locked();
    let check = action("Check for updates", Message::CheckUpdates, RAISED, TEXT)
        .on_press_maybe((free && !app.checking).then_some(Message::CheckUpdates));
    let head = row![text(concat!("stoop v", env!("CARGO_PKG_VERSION"))).size(SMALL).font(BOLD).width(Length::Fill), check]
        .align_y(Alignment::Center);
    let mut card = column![head].spacing(6);
    match &app.release {
        Some(Ok(None)) => card = card.push(text(format!("Up to date (v{})", crate::update::CURRENT)).size(12).color(GREEN)),
        Some(Ok(Some(release))) => {
            let tag = release.tag_name.trim_start_matches('v');
            let name = text(format!("Update available: v{tag}")).size(SMALL).color(ACCENT).width(Length::Fill);
            let copy = small_action("Copy link", TEXT, free.then_some(Message::CopyRelease));
            card = card
                .push(row![name, copy].spacing(6).align_y(Alignment::Center))
                .push(text(&release.html_url).size(12).color(MUTED).wrapping(text::Wrapping::Glyph));
        }
        Some(Err(why)) => card = card.push(text(why).size(12).color(DANGER_TEXT)),
        None if app.checking => card = card.push(text("Checking GitHub…").size(12).color(MUTED)),
        None => {}
    }
    container(card).padding(10).style(theme::card).into()
}

/// The line below the voices. While an agent works, nothing in it moves.
fn voices_status(app: &App) -> View<'_> {
    let (said, color) = match (&app.voices.fetch, &app.voices.feedback, &app.management.work) {
        _ if app.is_down() => ("Locked by the kill switch", MUTED),
        _ if app.is_locked() => ("Locked while an agent is running", MUTED),
        (_, _, Some(work)) => {
            let verb = match work.action {
                ModelAction::Verify => "Verifying",
                ModelAction::Download => "Downloading",
                ModelAction::Repair => "Repairing",
                ModelAction::Remove => "Removing",
            };
            let name = text(format!("{verb} {}…", work.item.name())).size(SMALL).width(Length::Fill);
            let cancel = small_action("Cancel", TEXT, Some(Message::StopManaging));
            return row![name, cancel].height(32).align_y(Alignment::Center).into();
        }
        (Some(fetch), _, _) => {
            let of = megabytes(fetch.total);
            let said = text(format!("Downloading {}: {} of {of} MB", fetch.voice.name, fetch.done / 1_000_000)).size(12);
            let bar = progress_bar(0.0..=fetch.total as f32, fetch.done as f32).girth(6).style(theme::progress);
            let cancel = small_action("Cancel", TEXT, Some(Message::Fetch(None)));
            let line = row![column![said, bar].spacing(6).width(Length::Fill), cancel].spacing(12).align_y(Alignment::Center);
            return container(line).height(32).align_y(Alignment::Center).into();
        }
        (_, Some(Ok(done)), _) => (done.as_str(), GREEN),
        (_, Some(Err(why)), _) => (why.as_str(), DANGER_TEXT),
        _ if app.management.open => ("Verify works offline. Downloads and repairs use Hugging Face or GitHub.", MUTED),
        _ if app.settings.speech_engine == Engine::System => ("Spoken on this computer by Speech Dispatcher", MUTED),
        _ if !app.voices.has_program => {
            ("Spoken on this computer. The first download from huggingface.co and github.com includes Piper.", MUTED)
        }
        _ => ("Spoken on this computer. Voices come from huggingface.co when you click Download.", MUTED),
    };
    container(text(said).size(12).color(color)).height(32).align_y(Alignment::Center).width(Length::Fill).clip(true).into()
}

/// Always stays in the same place so you can find it blindly.
fn kill(app: &App) -> View<'_> {
    let big = |icon: Icon, label, normal: Color, hovered: Color, color: Color| {
        let content = row![icon.view(18.0, color), text(label).size(15).font(BOLD)].spacing(8).align_y(Alignment::Center);
        button(container(content).center_x(Length::Fill)).width(Length::Fill).padding(14).style(theme::fill(normal, hovered, color, 14.0))
    };
    if app.is_down() {
        let (label, hovered, color) = if app.can_unlock() { ("Unlock", HOVER, TEXT) } else { ("Locked", RAISED, MUTED) };
        return big(Icon::Lock, label, RAISED, hovered, color).on_press(Message::Unlock).into();
    }
    big(Icon::Stop, "Stop everything", DANGER, Color::from_rgb8(0xB5, 0x2B, 0x31), Color::WHITE).on_press(Message::Kill).into()
}

#[cfg(test)]
mod tests {
    use std::{
        ops::{Deref, DerefMut},
        sync::{Mutex, MutexGuard, PoisonError},
    };

    use iced::{Rectangle, Settings};
    use iced_test::{
        Simulator,
        selector::{Candidate, Target},
    };

    use super::*;
    use crate::app::{
        HEIGHT, WIDTH,
        tests::{app_with, app_with_voices, ask_consent, start},
    };
    use crate::voice::speak::tests::{PIPER, PLAYER};

    const KEYS: &str = "DEEPSEEK_API_KEY=sk-secret\nSTOOP_CUSTOM_KEY=k-secret\n";

    /// Every window opens the graphics card. With several at once, the driver of an NVIDIA card crashes now and then.
    static SCREEN: Mutex<()> = Mutex::new(());

    /// Only one at a time, so a test must let go of it before the next one.
    struct Window<'a> {
        simulator: Simulator<'a, Message>,
        _screen: MutexGuard<'static, ()>,
    }

    impl<'a> Deref for Window<'a> {
        type Target = Simulator<'a, Message>;

        fn deref(&self) -> &Self::Target {
            &self.simulator
        }
    }

    impl DerefMut for Window<'_> {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.simulator
        }
    }

    impl Window<'_> {
        fn into_messages(self) -> impl Iterator<Item = Message> {
            self.simulator.into_messages().collect::<Vec<_>>().into_iter()
        }
    }

    fn window(app: &App) -> Window<'_> {
        let screen = SCREEN.lock().unwrap_or_else(PoisonError::into_inner);
        let settings = Settings { default_font: theme::FONT, ..Settings::default() };
        Window { simulator: Simulator::with_size(settings, [WIDTH, HEIGHT], view(app)), _screen: screen }
    }

    fn places<const N: usize>(app: &App, labels: [&str; N]) -> [Rectangle; N] {
        let mut window = window(app);
        labels.map(|label| window.find(label).unwrap_or_else(|e| panic!("{label}: {e}")).bounds())
    }

    fn shows(app: &App, label: &str) -> bool {
        window(app).find(label).is_ok()
    }

    fn place(app: &App, label: &str) -> Rectangle {
        places(app, [label])[0]
    }

    #[test]
    fn the_kill_switch_never_moves() {
        let (mut app, _daemon, _folder) = app_with(KEYS);
        for down in [false, true] {
            let label = if down { "Locked" } else { "Stop everything" };
            let all = [Tab::Control, Tab::Voice, Tab::Providers].map(|tab| {
                let _ = app.update(Message::Tab(tab));
                place(&app, label)
            });
            assert!(all[0] == all[1] && all[0] == all[2]);
            assert!(all[0].y + all[0].height < HEIGHT - 20.0);
            let mut window = window(&app);
            window.click(label).unwrap();
            assert!(window.into_messages().any(|message| matches!(message, Message::Kill | Message::Unlock)));
            let _ = app.update(Message::Kill);
        }
    }

    #[test]
    fn everything_above_the_kill_switch_fits() {
        let (mut app, _daemon, _folder) = app_with(KEYS);
        let kill = place(&app, "Stop everything").y - 14.0;
        let save = place(&app, "Save");
        // Everything in the tab is there without scrolling, and with it the warning about other providers.
        let last = place(&app, DISCLAIMER);
        assert!(last.y + last.height + 12.0 < save.y - 12.0, "{last:?} {save:?}");
        assert!(save.y + save.height + 10.0 < kill, "{save:?} {kill}");
        let _ = app.update(Message::Tab(Tab::Control));
        let field = window(&app).find(|part: Candidate<'_>| matches!(part, Candidate::TextInput { .. }).then(|| part.bounds())).unwrap();
        assert!(field.y + field.height < kill, "{field:?} {kill}");
    }

    #[test]
    fn the_question_about_screenshots_names_the_server_and_fits() {
        let (mut app, _daemon, _folder) = app_with(KEYS);
        start(&mut app, "Open the calculator");
        ask_consent(&mut app);
        // It appears even if the other tab was open.
        assert_eq!(app.tab, Tab::Control);
        for host in ["api.deepseek.com", "generativelanguage.googleapis.com", &format!("api.deepseek.com.{}.evil.example", "w".repeat(60))]
        {
            app.disclosure.as_mut().unwrap().to.host = host.into();
            assert!(question(host).contains(&host[host.len().saturating_sub(40)..]));
            let (text, allow) = (place(&app, &question(host)), place(&app, "Allow"));
            let field =
                window(&app).find(|part: Candidate<'_>| matches!(part, Candidate::TextInput { .. }).then(|| part.bounds())).unwrap();
            assert!(text.y + text.height <= allow.y, "{text:?} {allow:?}");
            // The card ends 12 above the field, and the button stays inside of it.
            assert!(allow.y + allow.height + 6.0 + 8.0 <= field.y - 12.0, "{host}: {allow:?} {field:?}");
        }
        for (label, yes) in [("Allow", true), ("Not now", false)] {
            let mut window = window(&app);
            window.click(label).unwrap();
            assert!(window.into_messages().any(|message| matches!(message, Message::Consent(answer) if answer == yes)));
        }
    }

    #[test]
    fn the_tab_does_nothing_while_an_agent_runs() {
        let clicks = |app: &App| {
            let mut window = window(app);
            for label in ["Gemini", "Custom", "Clear", "Save"] {
                window.click(label).unwrap();
            }
            window.into_messages().filter(|message| !matches!(message, Message::Release)).count()
        };
        let (mut app, _daemon, _folder) = app_with(KEYS);
        assert_eq!(clicks(&app), 4);
        start(&mut app, "Open the calculator");
        assert_eq!(clicks(&app), 0);
        assert!(window(&app).find("Locked while an agent is running").is_ok());
    }

    #[test]
    fn the_window_says_that_there_is_a_key_and_never_which() {
        let (app, _daemon, _folder) = app_with(KEYS);
        let mut window = window(&app);
        for text in ["Set", "Not set", "Clear", DISCLAIMER] {
            assert!(window.find(text).is_ok(), "{text}");
        }
        for text in ["sk-secret", "k-secret"] {
            assert!(window.find(text).is_err());
        }
    }

    /// Buttons with the same name, from top to bottom
    fn nth(label: &'static str, mut which: usize) -> impl FnMut(Candidate<'_>) -> Option<Target> + Send {
        move |part| {
            let is_it = matches!(part, Candidate::Text { content, .. } if content == label) && {
                which = which.wrapping_sub(1);
                which == usize::MAX
            };
            is_it.then(|| Target::from(part))
        }
    }

    /// What comes of these clicks, one after the other in the same window
    fn clicks(app: &App, labels: impl IntoIterator<Item = (&'static str, usize)>) -> Vec<Message> {
        let mut window = window(app);
        for (label, which) in labels {
            window.click(nth(label, which)).unwrap_or_else(|e| panic!("{label} {which}: {e}"));
        }
        window.into_messages().filter(|message| !matches!(message, Message::Release)).collect()
    }

    #[test]
    fn the_tabs_lead_to_each_other() {
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        for (label, tab, there) in [
            ("Control", Tab::Control, "Full Access"),
            ("Voice", Tab::Voice, "German voice"),
            ("Providers", Tab::Providers, "Active provider"),
            ("Voice", Tab::Voice, "English voice"),
        ] {
            let message = clicks(&app, [(label, 0)]).remove(0);
            assert!(matches!(message, Message::Tab(to) if to == tab));
            let _ = app.update(message);
            assert!(app.tab == tab && shows(&app, there), "{label}");
        }
    }

    #[test]
    fn every_voice_fits_and_can_be_chosen_played_and_removed() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        let status = "Spoken on this computer. Voices come from huggingface.co when you click Download.";
        let [stop, last, status] = places(&app, ["Stop everything", "Alba", status]);
        let kill = stop.y - 14.0;
        // Everything is there without scrolling.
        assert!(last.y + last.height + 28.0 < status.y && status.y + status.height + 10.0 < kill, "{last:?} {status:?} {kill}");
        let buttons = |which: usize| [(VOICES[which].name, 0), ("Preview", which), ("Remove", which)];
        let messages = clicks(&app, (0..VOICES.len()).flat_map(buttons));
        assert_eq!(messages.len(), 3 * VOICES.len());
        for (voice, three) in VOICES.iter().zip(messages.as_chunks::<3>().0) {
            let [Message::Choose(chosen), Message::Preview(Some(Sample::Voice(played))), Message::Remove(removed)] = three else {
                panic!("{}: {three:?}", voice.name)
            };
            assert!([chosen, played, removed].iter().all(|it| **it == voice), "{three:?}");
        }
        // The first one of each language, until you choose another one
        let are_chosen = |app: &App, names: [&str; 2]| {
            let mut window = window(app);
            assert!(window.find("Download").is_err() && window.find("Installed, 63 MB").is_ok());
            for (which, name) in names.into_iter().enumerate() {
                let (chosen, name) = (window.find(nth("Chosen", which)).unwrap().bounds(), window.find(name).unwrap().bounds());
                assert!((chosen.center_y() - name.center_y()).abs() < 4.0, "{which}: {chosen:?} {name:?}");
            }
        };
        are_chosen(&app, ["Kerstin", "Amy"]);
        let _ = app.update(Message::Choose(&VOICES[1]));
        are_chosen(&app, ["Ramona", "Amy"]);

        // Without the files there is a button that gets them, and it says how much that is.
        stage.speaker.piper.remove(&VOICES[2]).unwrap();
        app.voices.look();
        assert!(shows(&app, "Not installed, 20 MB"));
        assert!(matches!(&clicks(&app, [("Download", 0)])[..], [Message::Fetch(Some(it))] if *it == &VOICES[2]));
        let _task = app.update(Message::Fetch(Some(&VOICES[2])));
        let _ = app.update(Message::Fetching(1, 7_000_000));
        let [_, moved] = places(&app, ["Downloading Eva: 7 of 20 MB", "Stop everything"]);
        assert_eq!(moved, stop);
        // Only one at a time
        assert!(matches!(&clicks(&app, [("Download", 0), ("Cancel", 0)])[..], [Message::Fetch(None)]));
    }

    #[test]
    fn a_download_that_ends_during_a_run_only_shows_afterwards() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        stage.speaker.piper.remove(&VOICES[2]).unwrap();
        app.voices.look();
        let _task = app.update(Message::Fetch(Some(&VOICES[2])));
        start(&mut app, "Open the calculator");
        // The first call draws the picture, the others compare with it, pixel by pixel.
        let is_still = |app: &App, name: &str| {
            let picture = window(app).snapshot(&theme::theme()).unwrap();
            picture.matches_image(stage.folder.0.join(name)).unwrap()
        };
        assert!(is_still(&app, "voice"));
        for end in ["onnx", "onnx.json"] {
            std::fs::write(stage.folder.0.join(format!("models/{}.{end}", VOICES[2].id)), "{}").unwrap();
        }
        let _ = app.update(Message::Fetching(1, 20_000_000));
        let _ = app.update(Message::Fetched(1, Ok(())));
        assert!(is_still(&app, "voice") && shows(&app, "Not installed, 20 MB") && shows(&app, "Locked while an agent is running"));
        // Looking around does not bring it out either.
        let _ = app.update(Message::Tab(Tab::Control));
        assert!(is_still(&app, "control"));
        let _ = app.update(Message::Tab(Tab::Voice));
        assert!(is_still(&app, "voice"));
        let _ = app.update(Message::Agent(1, crate::agent::Event::End { result: crate::agent::Outcome::Done, text: "Done".into() }));
        assert!(!is_still(&app, "voice") && shows(&app, "Installed, 20 MB") && shows(&app, "Eva is ready."));
        assert!(!shows(&app, "Download") && app.voices.fetch.is_none());
    }

    #[test]
    fn management_describes_the_runtime_check_and_keeps_linked_models_read_only() {
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        let _ = app.update(Message::Management(true));
        let runtime = app.management.entries.iter_mut().find(|e| e.item == Item::Runtime).unwrap();
        runtime.state = State::Installed;
        let mut verified = runtime.clone();
        verified.state = State::Verified;
        let _task = app.update(Message::Manage(Item::Runtime, ModelAction::Verify));
        let id = app.management.work.as_ref().unwrap().id;
        let _ = app.update(Message::Managed(id, Ok(verified.clone())));
        assert!(shows(&app, "Piper executable verified."));
        app.management.entries = vec![verified];
        assert!(shows(&app, "Executable verified · 26 MB"));
        let folder = crate::env::tests::Folder::create();
        let model = crate::models::tests::speech_model(&folder);
        std::fs::write(folder.0.join("target"), b"good").unwrap();
        std::os::unix::fs::symlink("target", model.path()).unwrap();
        app.management.entries = vec![Entry::inspect(Item::Speech(model), &[model.part()])];
        for (state, label) in
            [(State::Installed, "Linked"), (State::Verified, "Verified (linked)"), (State::Corrupted, "Corrupted (linked)")]
        {
            app.management.entries[0].state = state;
            assert!(shows(&app, &format!("{label} · 1 MB")));
            assert!(!shows(&app, "Repair") && !shows(&app, "Remove") && !shows(&app, "Download"));
        }
    }

    #[test]
    fn management_lists_every_model_and_locks_every_action_without_moving_the_kill_switch() {
        for kill in [false, true] {
            let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
            let stop = place(&app, "Stop everything");
            let open = clicks(&app, [("Model management", 0)]).remove(0);
            let _ = app.update(open);
            assert_eq!(place(&app, "Stop everything"), stop);
            assert_eq!(app.management.entries.len(), crate::models::MODELS.len() + 2 + VOICES.len());
            for entry in &app.management.entries {
                assert!(shows(&app, entry.item.name()));
            }
            for (entry, state) in app.management.entries.iter_mut().zip([State::Installed, State::Partial, State::NotInstalled]) {
                entry.state = state;
            }
            let buttons = ["Verify", "Repair", "Resume", "Remove", "Download", "Check for updates", "Back"];
            let all = || buttons.map(|label| (label, 0));
            assert_eq!(clicks(&app, all()).len(), buttons.len());
            if kill {
                let _ = app.update(Message::Kill);
                assert_eq!(place(&app, "Locked").center_y(), stop.center_y());
            } else {
                start(&mut app, "Run");
                assert_eq!(place(&app, "Stop everything"), stop);
            }
            assert!(clicks(&app, all()).is_empty());
            for action in [ModelAction::Verify, ModelAction::Remove, ModelAction::Download, ModelAction::Repair] {
                let _ = app.update(Message::Manage(app.management.entries[0].item, action));
            }
            let _ = app.update(Message::CheckUpdates);
            assert!(app.management.work.is_none() && !app.checking);
        }
    }

    #[test]
    fn verification_repair_and_update_results_wait_for_the_last_frame_of_a_run() {
        for action in [ModelAction::Verify, ModelAction::Repair] {
            let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
            let item = Item::Voice(&VOICES[0]);
            let parts = app.voices.speaker.piper.parts(&VOICES[0]);
            if action == ModelAction::Verify {
                for part in &parts {
                    std::fs::File::create(&part.path).unwrap().set_len(part.bytes).unwrap();
                }
            }
            let _ = app.update(Message::Management(true));
            let _task = app.update(Message::Manage(item, action));
            let id = app.management.work.as_ref().unwrap().id;
            let _check = app.update(Message::CheckUpdates);
            start(&mut app, "Run");
            let frame = || stage.folder.0.join("management");
            let unchanged = |app: &App| window(app).snapshot(&theme::theme()).unwrap().matches_image(frame()).unwrap();
            assert!(unchanged(&app));
            let mut entry = app.management.entries.iter().find(|e| e.item == item).unwrap().clone();
            entry.state = State::Corrupted;
            let _ = app.update(Message::Managed(id, Ok(entry)));
            let _ = app.update(Message::Checked(Ok(None)));
            let _ = app.update(Message::StopManaging);
            assert!(unchanged(&app) && app.release.is_none() && app.management.work.is_some());
            let _ = app.update(Message::Agent(1, crate::agent::Event::End { result: crate::agent::Outcome::Done, text: "Done".into() }));
            assert!(!unchanged(&app) && app.management.work.is_none());
            assert!(shows(&app, &format!("Up to date (v{})", crate::update::CURRENT)));
            assert!(app.voices.feedback.as_ref().unwrap().is_err());
        }
    }

    #[test]
    fn control_download_does_not_move_during_a_run_even_when_it_ends() {
        let (mut app, _daemon, folder) = app_with(KEYS);
        let _ = app.update(Message::Tab(Tab::Control));
        crate::app::tests::offer_vad(&mut app);
        let _download = app.update(Message::Download(true));
        start(&mut app, "Run");
        let unchanged = |app: &App| window(app).snapshot(&theme::theme()).unwrap().matches_image(folder.0.join("control-stt")).unwrap();
        assert!(unchanged(&app));
        assert!(clicks(&app, [("Cancel", 0)]).is_empty());
        let _ = app.update(Message::Progress(1, 1_000_000));
        let _ = app.update(Message::Downloaded(1, Err("Network error".into())));
        assert!(unchanged(&app) && app.offer.is_some());
        let _ = app.update(Message::Agent(1, crate::agent::Event::End { result: crate::agent::Outcome::Done, text: "Done".into() }));
        assert!(app.offer.is_none() && shows(&app, "Network error"));
    }

    #[test]
    fn a_preview_can_be_stopped_where_it_began() {
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        let button = window(&app).find(nth("Preview", 1)).unwrap().bounds();
        let _task = app.update(Message::Preview(Some(Sample::Voice(&VOICES[1]))));
        assert!(place(&app, "Stop").center().distance(button.center()) < 2.0);
        assert!(matches!(&clicks(&app, [("Stop", 0)])[..], [Message::Preview(None)]));
        let _ = app.update(Message::Preview(None));
        let mut window = window(&app);
        assert!(window.find("Stop").is_err() && window.find(nth("Preview", 5)).is_ok());
    }

    #[test]
    fn engine_and_language_can_be_set_by_hand() {
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        assert!(shows(&app, "Results are read in the language they are written in"));
        let messages = clicks(&app, [("German", 0), ("System (spd-say)", 0)]);
        assert!(matches!(messages[..], [Message::SpokenLanguage(Language::De), Message::Engine(Engine::System)]));
        for message in messages {
            let _ = app.update(message);
        }
        {
            let mut window = window(&app);
            assert!(window.find("Every result is read with the German voice").is_ok());
            // The system has its own voices, there is nothing to manage.
            assert!(window.find("Kerstin").is_err() && window.find("Remove").is_err());
        }
        let messages = clicks(&app, [("Preview", 1), ("Piper (neural)", 0), ("Auto", 0)]);
        assert!(matches!(
            messages[..],
            [Message::Preview(Some(Sample::System(Language::En))), Message::Engine(Engine::Piper), Message::SpokenLanguage(Language::Auto)]
        ));
    }

    #[test]
    fn the_voices_do_nothing_while_an_agent_runs_or_after_a_kill() {
        type Lock = fn(&mut App);
        let locks: [(&str, Lock); 2] = [
            ("Locked while an agent is running", |app| start(app, "Open the calculator")),
            ("Locked by the kill switch", |app| drop(app.update(Message::Kill))),
        ];
        let buttons =
            ["Piper (neural)", "System (spd-say)", "Auto", "German", "English", "Kerstin", "Alba", "Preview", "Remove", "Download"];
        let all = || buttons.map(|label| (label, 0));
        for (status, lock) in locks {
            let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
            stage.speaker.piper.remove(&VOICES[2]).unwrap();
            app.voices.look();
            assert_eq!(clicks(&app, all()).len(), buttons.len());
            lock(&mut app);
            assert!(clicks(&app, all()).is_empty(), "{status}");
            assert!(shows(&app, status));
            // Looking around still works.
            assert!(matches!(clicks(&app, [("Control", 0)])[..], [Message::Tab(Tab::Control)]));
        }
    }

    #[test]
    #[ignore = "writes pictures of the window into the folder STOOP_PICTURES_OF_UI"]
    fn pictures() {
        let folder = std::path::PathBuf::from(std::env::var("STOOP_PICTURES_OF_UI").unwrap());
        let (mut app, _daemon, _folder) = app_with(KEYS);
        let shoot =
            |app: &App, name: &str| assert!(window(app).snapshot(&theme::theme()).unwrap().matches_image(folder.join(name)).unwrap());
        shoot(&app, "providers");
        let _ = app.update(Message::Provider(Provider::Custom));
        let _ = app.update(Message::Field(Field::Gemini, Typed("typed-secret".into())));
        let _ = app.update(Message::Save);
        shoot(&app, "invalid");
        let _ = app.update(Message::Tab(Tab::Control));
        shoot(&app, "control");
        start(&mut app, "Open the calculator");
        ask_consent(&mut app);
        shoot(&app, "consent");
        start(&mut app, "Open the calculator");
        let _ = app.update(Message::Tab(Tab::Providers));
        shoot(&app, "locked");
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        for voice in [&VOICES[1], &VOICES[2], &VOICES[5]] {
            stage.speaker.piper.remove(voice).unwrap();
        }
        app.voices.look();
        shoot(&app, "voices");
        let _task = app.update(Message::Preview(Some(Sample::Voice(&VOICES[0]))));
        let _task = app.update(Message::Fetch(Some(&VOICES[1])));
        let _ = app.update(Message::Fetching(1, 21_000_000));
        shoot(&app, "voices-download");
        start(&mut app, "Open the calculator");
        shoot(&app, "voices-locked");
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        app.voices = crate::voices::Voices::new(crate::voice::speak::Speaker::find());
        shoot(&app, "voices-empty");
        let _ = app.update(Message::Preview(Some(Sample::Voice(&VOICES[0]))));
        shoot(&app, "voices-missing");
        let _ = app.update(Message::Engine(Engine::System));
        shoot(&app, "voices-system");
    }
}
