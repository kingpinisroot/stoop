//! Layout of the window, from top to bottom.

use iced::{
    Alignment, Color, Element, Length, Padding, Pixels,
    widget::{Space, button, column, container, mouse_area, pick_list, progress_bar, row, scrollable, text, text_input, toggler},
};

use crate::{
    agent::Access,
    app::{App, Kind, Message, Offer},
    orb::{Icon, tone},
    settings::Language,
    theme::{self, ACCENT, AMBER, BASE, BOLD, DANGER, DANGER_TEXT, GREEN, HOVER, MUTED, RAISED, SURFACE, TEXT},
    voice::stt::Place,
};

const SMALL: f32 = 13.0;

type View<'a> = Element<'a, Message>;

pub fn view(app: &App) -> View<'_> {
    let body = column![
        app.orb.view(app.is_talkable().then_some(Message::Talk(true)), 164.0, false),
        state(app),
        Space::new().height(14),
        mode(app),
        Space::new().height(12),
        voice(app),
        Space::new().height(12),
        match &app.offer {
            Some(offer) => download(offer),
            None => ticker(app),
        },
        Space::new().height(12),
        command(app),
        Space::new().height(12),
        kill(app),
    ];
    let page = column![header(), container(body).padding(Padding { top: 0.0, right: 20.0, bottom: 20.0, left: 20.0 })];
    container(page).width(Length::Fill).height(Length::Fill).style(theme::window).into()
}

fn header<'a>() -> View<'a> {
    let small = |icon: Icon, message| {
        button(icon.view(16.0, MUTED)).padding(8).style(theme::fill(Color::TRANSPARENT, RAISED, MUTED, 8.0)).on_press(message)
    };
    let bar = row![
        text("stoop").size(14).font(BOLD),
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

fn mode(app: &App) -> View<'_> {
    let choice = |label, access, on: Color, tint: Color| {
        let active = app.access == access;
        let (normal, hovered, color) = if active { (tint, tint, on) } else { (Color::TRANSPARENT, RAISED, MUTED) };
        button(text(label).size(14).font(BOLD).center().width(Length::Fill))
            .width(Length::Fill)
            .padding(9)
            .style(theme::fill(normal, hovered, color, 9.0))
            .on_press_maybe((!app.is_locked()).then_some(Message::Access(access)))
    };
    let switch = container(
        row![choice("Safe", Access::Safe, TEXT, HOVER), choice("Full Access", Access::Full, AMBER, AMBER.scale_alpha(0.18))].spacing(4),
    )
    .padding(4)
    .style(theme::card);
    let about = match app.access {
        Access::Safe => text("Asks you before anything risky").color(MUTED),
        Access::Full => text("At your own risk: clicks run without asking").color(AMBER),
    };
    let turbo = toggle("Turbo", app.turbo, Message::Turbo, !app.is_locked());
    let below = row![about.size(12).width(Length::Fill), turbo].spacing(8).padding([0, 12]).align_y(Alignment::Center);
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

fn download(offer: &Offer) -> View<'_> {
    let size = |bytes: u64| bytes / 1_000_000;
    let action = |label, message, normal, color| {
        button(text(label).size(SMALL).font(BOLD)).padding([7, 14]).style(theme::fill(normal, HOVER, color, 8.0)).on_press(message)
    };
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
