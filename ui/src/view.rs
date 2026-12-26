//! Layout of the window, from top to bottom.

use iced::{
    Alignment, Color, Element, Length, Padding, Pixels,
    widget::{Space, button, column, container, mouse_area, pick_list, progress_bar, row, scrollable, text, text_input, toggler},
};

use crate::{
    agent::Access,
    app::{App, Disclosure, Kind, Message, Offer, Tab},
    orb::{Icon, tone},
    providers::{Field, Key, Provider, Typed},
    settings::Language,
    theme::{self, ACCENT, AMBER, BASE, BOLD, DANGER, DANGER_TEXT, GREEN, HOVER, MUTED, RAISED, SURFACE, TEXT},
    voice::stt::Place,
};

const SMALL: f32 = 13.0;

type View<'a> = Element<'a, Message>;

pub fn view(app: &App) -> View<'_> {
    let tab = match app.tab {
        Tab::Control => control(app),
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
            (None, Some(offer)) => download(offer),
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

fn download(offer: &Offer) -> View<'_> {
    let size = |bytes: u64| bytes / 1_000_000;
    let content = match offer.done {
        None => column![
            text(format!(
                "{} is not on this computer yet. Download {} MB from huggingface.co? Your voice stays here.",
                offer.models[0].name,
                size(offer.total()).max(1)
            ))
            .size(SMALL),
            row![action("Download", Message::Download(true), ACCENT, BASE), action("Not now", Message::Download(false), RAISED, TEXT)]
                .spacing(8),
        ],
        Some(done) => column![
            text(format!("Downloading {}: {} of {} MB", offer.models[0].name, size(done), size(offer.total()))).size(SMALL),
            progress_bar(0.0..=offer.total() as f32, done as f32).girth(6).style(theme::progress),
            action("Cancel", Message::Download(false), RAISED, TEXT),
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
    use iced::{Rectangle, Settings};
    use iced_test::{Simulator, selector::Candidate};

    use super::*;
    use crate::app::{
        HEIGHT, WIDTH,
        tests::{app_with, ask_consent, start},
    };

    const KEYS: &str = "DEEPSEEK_API_KEY=sk-secret\nSTOOP_CUSTOM_KEY=k-secret\n";

    fn window(app: &App) -> Simulator<'_, Message> {
        Simulator::with_size(Settings { default_font: theme::FONT, ..Settings::default() }, [WIDTH, HEIGHT], view(app))
    }

    fn place(app: &App, label: &str) -> Rectangle {
        window(app).find(label).unwrap_or_else(|e| panic!("{label}: {e}")).bounds()
    }

    #[test]
    fn the_kill_switch_never_moves() {
        let (mut app, _daemon, _folder) = app_with(KEYS);
        for down in [false, true] {
            let label = if down { "Locked" } else { "Stop everything" };
            let both = [Tab::Control, Tab::Providers].map(|tab| {
                let _ = app.update(Message::Tab(tab));
                place(&app, label)
            });
            assert_eq!(both[0], both[1]);
            assert!(both[0].y + both[0].height < HEIGHT - 20.0);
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
    }
}
