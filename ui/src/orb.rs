//! Der Orb zeigt, was gerade passiert, und ist zugleich die Sprechtaste. Dazu die gezeichneten Symbole.
//!
//! Nur in bewegten Zuständen und während eines Farbwechsels läuft eine Uhr. Sonst wird nichts neu gezeichnet.

use std::f32::consts::TAU;

use iced::{
    Color, Degrees, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
    mouse::{self, Cursor, Interaction},
    widget::{
        Action,
        canvas::{self, Cache, Canvas, Frame, Geometry, LineCap, LineJoin, Path, Stroke, gradient::Linear, path::Arc},
    },
};

use crate::theme::{ACCENT, AMBER, DANGER, DEEP, HOVER, MUTED, TEXT};

const RADIUS: f32 = 46.0;
/// Halbwertszeit der Übergänge in Sekunden
const SETTLE: f32 = 0.07;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    /// Ohne Daemon geht nichts.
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

impl Mood {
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

    /// Wie hell der Schein ringsum ist.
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
    /// Ziel von `level`
    loudness: f32,
    time: f32,
    /// Wer in GNOME die Animationen abschaltet, bekommt hier auch keine.
    pub calm: bool,
    cache: Cache,
}

impl Orb {
    pub fn show(&mut self, mood: Mood) {
        if self.mood == mood {
            return;
        }
        self.mood = mood;
        if mood != Mood::Listening {
            self.loudness = 0.0;
        }
        if self.calm {
            self.settle();
        }
        self.cache.clear();
    }

    pub fn mood(&self) -> Mood {
        self.mood
    }

    pub fn hear(&mut self, level: f32) {
        self.loudness = level;
        if self.calm {
            self.level = level;
            self.cache.clear();
        }
    }

    fn settle(&mut self) {
        (self.light, self.dark) = self.mood.color();
        (self.glow, self.level) = (self.mood.glow(), self.loudness);
    }

    /// Ob die Uhr laufen muss.
    pub fn is_moving(&self) -> bool {
        !self.calm && (self.mood.moves() || !self.is_settled())
    }

    fn is_settled(&self) -> bool {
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

    pub fn view<'a, Message: Clone + 'a>(&'a self, on_press: Option<Message>, height: f32) -> Element<'a, Message> {
        Canvas::new(View { orb: self, on_press }).width(Length::Fill).height(height).into()
    }

    fn draw(&self, frame: &mut Frame) {
        let center = frame.center();
        // Viele fast durchsichtige Kreise ergeben einen weichen Schein, auch ohne Grafikkarte.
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
        // Ein Glanzlicht oben links macht aus der Scheibe eine Kugel.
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

    /// Beim Vorlesen gibt es keinen Pegel, da schwingt der Orb von selbst.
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
        vec![self.orb.cache.draw(renderer, bounds.size(), |frame| self.orb.draw(frame))]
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
    /// Gezeichnet in einem Feld von 24 × 24, wie bei Lucide.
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
        // Die Kanten von „Stop“ liegen auf ganzen Punkten. Halb durchsichtige Kanten malt tiny-skia beim Neuzeichnen der
        // Umgebung manchmal doppelt, das wäre ein kurzes Aufhellen.
        let half = size / 4.0;
        let snap = |start: f32, center: f32| (start + center - half).round() + half - start;
        let center = Point::new(snap(bounds.x, bounds.width / 2.0), snap(bounds.y, bounds.height / 2.0));
        self.icon.draw(&mut frame, center, size, self.color, 0.0);
        vec![frame.into_geometry()]
    }
}

/// Farbe der Schrift zum Zustand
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
            orb.show(mood);
            let ticks = (0..200).take_while(|_| orb.is_moving().then(|| orb.tick(0.033)).is_some()).count();
            assert!((1..60).contains(&ticks), "{mood:?}: {ticks} Bilder");
        }
        let mut orb = Orb::default();
        orb.show(Mood::Thinking);
        (0..100).for_each(|_| orb.tick(0.033));
        assert!(orb.is_moving());
        let mut calm = Orb { calm: true, ..Orb::default() };
        calm.show(Mood::Thinking);
        assert!(!calm.is_moving() && calm.is_settled());
    }
}
