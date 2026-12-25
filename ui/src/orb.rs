//! The orb shows what is happening right now and is also the speak button. Plus the drawn icons.
//!
//! A clock only runs in moving states and during a color change. Otherwise nothing is redrawn.

use std::f32::consts::TAU;

use iced::{
    Color, Degrees, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
    mouse::{self, Cursor, Interaction},
    widget::{
        Action,
        canvas::{self, Cache, Canvas, Frame, Geometry, LineCap, LineJoin, Path, Stroke, gradient::Linear, path::Arc},
    },
};

use serde::{Deserialize, Serialize};

use crate::theme::{ACCENT, AMBER, DANGER, DEEP, HOVER, MUTED, TEXT};

const RADIUS: f32 = 46.0;
/// Half-life of the transitions in seconds
const SETTLE: f32 = 0.07;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mood {
    /// Nothing works without the daemon.
    #[default]
    Offline,
    Idle,
    Listening,
    Thinking,
    Acting,
    Asking,
    Paused,
    Speaking,
    Locked,
}

/// The floating cloud and its X11 input mask share these logical coordinates.
pub const STOP_X: f32 = 41.0;
pub const STOP_Y: f32 = 52.0;
pub const STOP_RADIUS: f32 = 13.0;

impl Mood {
    pub fn activity(self) -> Option<&'static str> {
        Some(match self {
            Self::Listening => "Listening",
            Self::Acting => "Working",
            Self::Thinking => "Thinking",
            Self::Speaking => "Speaking",
            Self::Asking => "Confirm",
            Self::Paused => "Paused",
            _ => return None,
        })
    }

    fn color(self) -> (Color, Color) {
        match self {
            Self::Offline => (MUTED, HOVER),
            Self::Idle => (ACCENT, DEEP),
            Self::Listening | Self::Speaking => (Color::from_rgb8(0xD0, 0xBD, 0xFF), Color::from_rgb8(0x7C, 0x5C, 0xFF)),
            Self::Thinking => (Color::from_rgb8(0x9B, 0xA6, 0xFF), Color::from_rgb8(0x4A, 0x3C, 0xC8)),
            Self::Acting => (Color::from_rgb8(0xE2, 0x9B, 0xFF), Color::from_rgb8(0x8A, 0x3F, 0xD6)),
            Self::Asking => (AMBER, Color::from_rgb8(0xA8, 0x66, 0x1E)),
            Self::Paused => (MUTED, DEEP),
            Self::Locked => (Color::from_rgb8(0xF0, 0x6A, 0x6E), DANGER),
        }
    }

    /// How bright the glow around it is.
    fn glow(self) -> f32 {
        match self {
            Self::Offline => 0.0,
            Self::Idle | Self::Paused => 0.45,
            Self::Locked => 0.6,
            _ => 1.0,
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Offline | Self::Idle | Self::Listening => Icon::Mic,
            Self::Thinking => Icon::Dots,
            Self::Acting => Icon::Pointer,
            Self::Asking => Icon::Question,
            Self::Paused => Icon::Pause,
            Self::Speaking => Icon::Wave,
            Self::Locked => Icon::Lock,
        }
    }

    fn moves(self) -> bool {
        !matches!(self, Self::Offline | Self::Idle | Self::Paused | Self::Locked)
    }
}

#[derive(Default)]
pub struct Orb {
    mood: Mood,
    light: Color,
    dark: Color,
    glow: f32,
    level: f32,
    /// Target for `level`
    loudness: f32,
    time: f32,
    /// If you turn off animations in GNOME, you get none here either.
    pub calm: bool,
    /// An agent is looking at the screen. Anything that moves would hold up its screenshots.
    still: bool,
    cache: Cache,
}

impl Orb {
    pub fn show(&mut self, mood: Mood, still: bool) {
        if (self.mood, self.still) == (mood, still) {
            return;
        }
        (self.mood, self.still) = (mood, still);
        if mood != Mood::Listening {
            self.loudness = 0.0;
        }
        if self.calm || still {
            self.settle();
        }
        self.cache.clear();
    }

    pub fn set_calm(&mut self, calm: bool) {
        self.calm = calm;
        if calm {
            self.settle();
            self.cache.clear();
        }
    }

    pub fn mood(&self) -> Mood {
        self.mood
    }

    pub fn hear(&mut self, level: f32) {
        if self.loudness == level {
            return;
        }
        self.loudness = level;
        if self.calm || self.still {
            self.level = level;
            self.cache.clear();
        }
    }

    pub fn loudness(&self) -> f32 {
        self.loudness
    }

    fn settle(&mut self) {
        self.time = 0.0;
        (self.light, self.dark) = self.mood.color();
        (self.glow, self.level) = (self.mood.glow(), self.loudness);
    }

    /// Whether the clock needs to run.
    pub fn is_moving(&self) -> bool {
        !self.calm && !self.still && (self.mood.moves() || !self.is_settled())
    }

    pub fn is_settled(&self) -> bool {
        (self.light, self.dark, self.glow, self.level) == {
            let (light, dark) = self.mood.color();
            (light, dark, self.mood.glow(), self.loudness)
        }
    }

    pub fn tick(&mut self, seconds: f32) {
        self.time += seconds;
        let rest = 0.5_f32.powf(seconds / SETTLE);
        let (light, dark) = self.mood.color();
        let near = |from: f32, to: f32| if (from - to).abs() < 0.004 { to } else { to + (from - to) * rest };
        let blend =
            |from: Color, to: Color| Color { r: near(from.r, to.r), g: near(from.g, to.g), b: near(from.b, to.b), a: near(from.a, to.a) };
        (self.light, self.dark) = (blend(self.light, light), blend(self.dark, dark));
        self.glow = near(self.glow, self.mood.glow());
        self.level = near(self.level, self.loudness);
        self.cache.clear();
    }

    pub fn view<'a, Message: Clone + 'a>(&'a self, on_press: Option<Message>, height: f32, floating: bool) -> Element<'a, Message> {
        Canvas::new(View { orb: self, on_press, floating }).width(Length::Fill).height(height).into()
    }

    fn cloud(&self, frame: &mut Frame) {
        let c = frame.center();
        let ink = Color::from_rgb8(25, 43, 74);
        let pulse = if self.is_waving() { 1.4 * (self.time * 3.0).sin() + 3.0 * self.voice() } else { 0.0 };
        // Six rounded lobes, with a soft glass rim around the blue core.
        let cloud = |center: Point, radius: f32| {
            Path::new(|p| {
                let at = |i: usize| {
                    let t = TAU * i as f32 / 96.0;
                    let wave = (6.0 * (t - 0.16)).cos();
                    let r = radius * (1.0 + 0.064 * wave - 0.014 * (2.0 * wave * wave - 1.0));
                    center + Vector::new(t.cos(), t.sin()) * r
                };
                p.move_to(at(0));
                for i in 1..96 {
                    p.line_to(at(i));
                }
                p.close();
            })
        };
        let radius = 32.0 + pulse;
        for i in 0..10 {
            frame.fill(&cloud(c + Vector::new(0.0, 3.0), radius + i as f32), ink.scale_alpha(0.025));
        }
        let (top, bottom) = match self.mood {
            Mood::Locked => (Color::from_rgb8(255, 215, 210), Color::from_rgb8(240, 118, 128)),
            Mood::Offline => (Color::from_rgb8(232, 237, 245), Color::from_rgb8(162, 175, 196)),
            _ => (Color::from_rgb8(193, 232, 255), Color::from_rgb8(126, 157, 221)),
        };
        let body = Linear::new(c - Vector::new(7.0, 30.0), c + Vector::new(7.0, 30.0)).add_stop(0.0, top).add_stop(1.0, bottom);
        frame.fill(&cloud(c, radius), canvas::Gradient::Linear(body));
        for i in 0..10 {
            frame.stroke(&cloud(c, radius - i as f32 * 0.53), line(Color::WHITE.scale_alpha(0.085 - i as f32 * 0.007), 2.0 + i as f32));
        }
        frame.stroke(&cloud(c, radius), line(Color::WHITE.scale_alpha(0.9), 1.5));
        let icon = match self.mood {
            Mood::Idle | Mood::Listening => Icon::Pointer,
            m => m.icon(),
        };
        icon.draw(frame, c, 25.0, ink, self.time);

        if let Some(label) = self.mood.activity() {
            let pill = c + Vector::new(0.0, STOP_Y);
            let shape = |y| Path::rounded_rectangle(pill + Vector::new(-59.0, y - 18.0), Size::new(118.0, 36.0), 18.0.into());
            for i in 1..7 {
                frame.fill(&shape(i as f32), ink.scale_alpha(0.035));
            }
            frame.fill(&shape(0.0), Color::WHITE);
            frame.stroke(&shape(0.0), line(ink.scale_alpha(0.12), 1.0));
            frame.fill_text(canvas::Text {
                content: label.into(),
                position: pill - Vector::new(14.0, 0.0),
                color: ink,
                size: 14.0.into(),
                font: crate::theme::FONT,
                align_x: iced::widget::text::Alignment::Center,
                align_y: iced::alignment::Vertical::Center,
                ..Default::default()
            });
            let stop = pill + Vector::new(STOP_X, 0.0);
            frame.fill(&Path::circle(stop, STOP_RADIUS), Color::from_rgb8(13, 18, 29));
            frame.fill(&Path::rounded_rectangle(stop - Vector::new(5.0, 5.0), Size::new(10.0, 10.0), 2.5.into()), Color::WHITE);
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let center = frame.center();
        // Many almost transparent circles make a soft glow, even without a graphics card.
        let breath = if self.mood.moves() { 1.0 + 0.05 * (self.time * 2.2).sin() } else { 1.0 };
        let reach = RADIUS * (0.72 + 0.25 * self.level) * breath;
        for step in 0..24 {
            let part = step as f32 / 24.0;
            frame.fill(&Path::circle(center, RADIUS + reach * (1.0 - part)), self.dark.scale_alpha(0.028 * self.glow * (0.4 + part)));
        }
        if self.mood == Mood::Acting {
            for ring in 0..2 {
                let age = (self.time / 1.6 + ring as f32 / 2.0).fract();
                let stroke = Stroke::default().with_width(2.0).with_color(self.light.scale_alpha(0.45 * (1.0 - age)));
                frame.stroke(&Path::circle(center, RADIUS + 34.0 * age), stroke);
            }
        }
        if self.is_waving() {
            let swing = 2.5 + 15.0 * self.voice();
            for (turn, alpha) in [(0.0, 0.30), (2.1, 0.18)] {
                frame.fill(&self.wobble(center, RADIUS + 3.0 + swing * 0.6, swing, turn), self.light.scale_alpha(alpha));
            }
        }
        let corner = Vector::new(RADIUS * 0.7, RADIUS * 0.8);
        let body = Linear::new(center - corner, center + corner).add_stop(0.0, self.light).add_stop(1.0, self.dark);
        frame.fill(&Path::circle(center, RADIUS), canvas::Gradient::Linear(body));
        // A highlight at the top left turns the disc into an orb.
        for step in 0..8 {
            let spot = center - Vector::new(RADIUS * 0.28, RADIUS * 0.34);
            frame.fill(&Path::circle(spot, RADIUS * (0.52 - 0.055 * step as f32)), Color::WHITE.scale_alpha(0.022));
        }
        if self.mood == Mood::Thinking {
            for arm in 0..3 {
                let start = self.time * 3.0 + arm as f32 * TAU / 3.0;
                let arc = Path::new(|path| {
                    path.arc(Arc { center, radius: RADIUS + 9.0, start_angle: start.into(), end_angle: (start + 1.0).into() });
                });
                frame.stroke(&arc, line(self.light.scale_alpha(0.8), 3.0));
            }
        }
        let size = 34.0;
        self.mood.icon().draw(
            frame,
            center,
            size,
            Color::WHITE.scale_alpha(if self.mood == Mood::Offline { 0.6 } else { 0.96 }),
            self.time,
        );
    }

    fn is_waving(&self) -> bool {
        matches!(self.mood, Mood::Listening | Mood::Speaking | Mood::Asking)
    }

    /// There is no level during speech output, so the orb oscillates on its own.
    fn voice(&self) -> f32 {
        if self.mood == Mood::Speaking { 0.3 + 0.2 * (self.time * 7.0).sin() * (self.time * 2.3).cos() } else { self.level }
    }

    fn wobble(&self, center: Point, radius: f32, swing: f32, turn: f32) -> Path {
        let point = |step: usize| {
            let angle = step as f32 / 96.0 * TAU;
            let wave = (angle * 3.0 + self.time * 2.6 + turn).sin() * 0.55 + (angle * 5.0 - self.time * 3.7 + turn).sin() * 0.45;
            let radius = radius + swing * 0.5 * wave;
            center + Vector::new(angle.cos(), angle.sin()) * radius
        };
        Path::new(|path| {
            path.move_to(point(0));
            (1..96).for_each(|step| path.line_to(point(step)));
            path.close();
        })
    }
}

struct View<'a, Message> {
    orb: &'a Orb,
    on_press: Option<Message>,
    floating: bool,
}

impl<Message> View<'_, Message> {
    fn is_over(&self, bounds: Rectangle, cursor: Cursor) -> bool {
        self.on_press.is_some()
            && cursor.position_in(bounds).is_some_and(|at| at.distance(Point::new(bounds.width / 2.0, bounds.height / 2.0)) <= RADIUS + 8.0)
    }
}

impl<Message: Clone> canvas::Program<Message> for View<'_, Message> {
    type State = ();

    fn update(&self, (): &mut (), event: &Event, bounds: Rectangle, cursor: Cursor) -> Option<Action<Message>> {
        let pressed = matches!(event, Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)));
        (pressed && self.is_over(bounds, cursor)).then(|| self.on_press.clone().map(Action::publish)).flatten()
    }

    fn draw(&self, (): &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        vec![self.orb.cache.draw(renderer, bounds.size(), |frame| if self.floating { self.orb.cloud(frame) } else { self.orb.draw(frame) })]
    }

    fn mouse_interaction(&self, (): &(), bounds: Rectangle, cursor: Cursor) -> Interaction {
        if self.is_over(bounds, cursor) { Interaction::Pointer } else { Interaction::default() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Mic,
    Dots,
    Pointer,
    Question,
    Wave,
    Lock,
    Send,
    Stop,
    Pause,
    Play,
    Minimize,
    Close,
}

fn line(color: Color, width: f32) -> Stroke<'static> {
    Stroke { line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default().with_color(color).with_width(width) }
}

impl Icon {
    /// Drawn in a 24 × 24 grid, as with Lucide.
    fn draw(self, frame: &mut Frame, center: Point, size: f32, color: Color, time: f32) {
        let scale = size / 24.0;
        let at = |x: f32, y: f32| center + Vector::new(x - 12.0, y - 12.0) * scale;
        let stroke = line(color, 2.0 * scale);
        let lines = |frame: &mut Frame, points: &[(f32, f32)]| {
            let path = Path::new(|path| {
                path.move_to(at(points[0].0, points[0].1));
                points[1..].iter().for_each(|&(x, y)| path.line_to(at(x, y)));
            });
            frame.stroke(&path, stroke);
        };
        let arc = |frame: &mut Frame, x: f32, y: f32, radius: f32, from: f32, to: f32| {
            let arc = Arc { center: at(x, y), radius: radius * scale, start_angle: Degrees(from).into(), end_angle: Degrees(to).into() };
            frame.stroke(&Path::new(|path| path.arc(arc)), stroke);
        };
        let square = |x: f32, y: f32, width: f32, height: f32, radius: f32| {
            Path::rounded_rectangle(at(x, y), Size::new(width * scale, height * scale), (radius * scale).into())
        };
        match self {
            Self::Mic => {
                frame.fill(&square(9.0, 2.0, 6.0, 13.0, 3.0), color);
                arc(frame, 12.0, 11.0, 7.0, 0.0, 180.0);
                lines(frame, &[(12.0, 18.0), (12.0, 22.0)]);
            }
            Self::Dots => {
                for dot in 0..3 {
                    let lift = (time * 5.0 - dot as f32 * 0.9).sin().max(0.0) * 2.5;
                    frame.fill(&Path::circle(at(5.0 + 7.0 * dot as f32, 12.0 - lift), 2.0 * scale), color);
                }
            }
            Self::Pointer => {
                let path = Path::new(|path| {
                    path.move_to(at(5.0, 3.0));
                    [(19.5, 11.0), (12.6, 12.9), (9.2, 19.5)].iter().for_each(|&(x, y)| path.line_to(at(x, y)));
                    path.close();
                });
                frame.fill(&path, color);
                frame.stroke(&path, stroke);
            }
            Self::Question => {
                arc(frame, 12.0, 8.0, 4.0, -170.0, 60.0);
                lines(frame, &[(14.0, 11.46), (12.0, 13.2), (12.0, 15.0)]);
                frame.fill(&Path::circle(at(12.0, 19.5), 1.5 * scale), color);
            }
            Self::Wave => {
                for (x, half) in [(4.0, 2.0), (8.0, 6.0), (12.0, 9.0), (16.0, 6.0), (20.0, 2.0)] {
                    lines(frame, &[(x, 12.0 - half), (x, 12.0 + half)]);
                }
            }
            Self::Lock => {
                frame.fill(&square(4.0, 11.0, 16.0, 10.0, 2.5), color);
                arc(frame, 12.0, 7.5, 4.5, 180.0, 360.0);
                lines(frame, &[(7.5, 7.5), (7.5, 11.0)]);
                lines(frame, &[(16.5, 7.5), (16.5, 11.0)]);
            }
            Self::Send => {
                lines(frame, &[(12.0, 19.0), (12.0, 5.0)]);
                lines(frame, &[(6.0, 11.0), (12.0, 5.0), (18.0, 11.0)]);
            }
            Self::Stop => frame.fill(&square(6.0, 6.0, 12.0, 12.0, 2.5), color),
            Self::Pause => {
                frame.fill(&square(6.0, 5.0, 4.0, 14.0, 1.5), color);
                frame.fill(&square(14.0, 5.0, 4.0, 14.0, 1.5), color);
            }
            Self::Play => {
                let path = Path::new(|path| {
                    path.move_to(at(8.0, 5.5));
                    [(18.5, 12.0), (8.0, 18.5)].iter().for_each(|&(x, y)| path.line_to(at(x, y)));
                    path.close();
                });
                frame.fill(&path, color);
                frame.stroke(&path, stroke);
            }
            Self::Minimize => lines(frame, &[(6.0, 12.0), (18.0, 12.0)]),
            Self::Close => {
                lines(frame, &[(7.0, 7.0), (17.0, 17.0)]);
                lines(frame, &[(17.0, 7.0), (7.0, 17.0)]);
            }
        }
    }

    pub fn view<'a, Message: 'a>(self, size: f32, color: Color) -> Element<'a, Message> {
        Canvas::new(Drawn { icon: self, color }).width(size).height(size).into()
    }
}

struct Drawn {
    icon: Icon,
    color: Color,
}

impl<Message> canvas::Program<Message> for Drawn {
    type State = ();

    fn draw(&self, (): &(), renderer: &Renderer, _: &Theme, bounds: Rectangle, _: Cursor) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let size = bounds.width.min(bounds.height);
        // The edges of "Stop" lie on whole points. tiny-skia sometimes paints semi-transparent edges twice when
        // redrawing the surroundings, which would be a brief brightening.
        let half = size / 4.0;
        let snap = |start: f32, center: f32| (start + center - half).round() + half - start;
        let center = Point::new(snap(bounds.x, bounds.width / 2.0), snap(bounds.y, bounds.height / 2.0));
        self.icon.draw(&mut frame, center, size, self.color, 0.0);
        vec![frame.into_geometry()]
    }
}

/// Text color for the mood
pub fn tone(mood: Mood) -> Color {
    match mood {
        Mood::Asking => AMBER,
        Mood::Locked => crate::theme::DANGER_TEXT,
        _ => TEXT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stands_still_when_nothing_happens() {
        for mood in [Mood::Idle, Mood::Offline, Mood::Paused, Mood::Locked] {
            let mut orb = Orb::default();
            orb.show(mood, false);
            let ticks = (0..200).take_while(|_| orb.is_moving().then(|| orb.tick(0.033)).is_some()).count();
            assert!((1..60).contains(&ticks), "{mood:?}: {ticks} Bilder");
        }
        let mut orb = Orb::default();
        orb.show(Mood::Thinking, false);
        (0..100).for_each(|_| orb.tick(0.033));
        assert!(orb.is_moving());
        orb.show(Mood::Thinking, true);
        assert!(!orb.is_moving() && orb.is_settled());
        let mut calm = Orb { calm: true, ..Orb::default() };
        calm.show(Mood::Thinking, false);
        assert!(!calm.is_moving() && calm.is_settled());
    }
}
